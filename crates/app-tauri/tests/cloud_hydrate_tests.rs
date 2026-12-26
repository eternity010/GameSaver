use gamesaver_app_lib::commands::{
    get_cover_inner, get_workbench_inner, hydrate_cloud_library_inner, install_remote_body_inner,
    package_game_inner, save_manual_rule_inner, set_cover_file_inner,
};
use gamesaver_app_lib::state::{DesktopAppState, StoredRemoteConfig};
use gamesaver_rule_engine::{FileScopePolicy, FileScopeRule, PlatformSource, ScopeRule};
use gamesaver_save_vault::{
    CommitSnapshotRequest, RegisterGameRequest, SnapshotKind, SyncRemoteRecord,
};
use gamesaver_sync_engine::{OpenDalDriverConfig, SyncCoordinator};
use std::fs;
use tempfile::TempDir;

#[tokio::test]
async fn new_machine_cloud_hydration_populates_uninstalled_bodies_matches_local_steam_and_supports_inplace_install()
{
    let tmp = TempDir::new().unwrap();
    let shared_cloud = tmp.path().join("SharedCloud");
    fs::create_dir_all(&shared_cloud).unwrap();

    let remote_cfg = StoredRemoteConfig::OpenDal(OpenDalDriverConfig::Fs {
        root: shared_cloud.to_string_lossy().into_owned(),
    });
    let bind_remote = |st: &DesktopAppState| {
        st.vault
            .upsert_sync_remote(&SyncRemoteRecord {
                remote_id: "cloud-1".into(),
                name: "BaiduMock".into(),
                driver: "fs".into(),
                config_encrypted: st.seal_remote_config(&remote_cfg).unwrap(),
                e2e_enabled: false,
                enabled: true,
            })
            .unwrap();
    };

    // --- 机器 A：1 款单机托管游戏（含封面+规则+快照+云本体）+ 2 款 Steam 游戏（无云本体）---
    let state_a = DesktopAppState::initialize(tmp.path().join("machine-a")).unwrap();
    bind_remote(&state_a);

    let solo_dir = tmp.path().join("MachineA/SoloRPG");
    fs::create_dir_all(solo_dir.join("save")).unwrap();
    fs::write(solo_dir.join("Solo.exe"), b"MZ-solo-binary").unwrap();
    fs::write(solo_dir.join("save/slot1.sav"), b"solo-progress-v1").unwrap();

    let cover_src = tmp.path().join("solo-cover.png");
    let png_bytes: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R',
    ];
    fs::write(&cover_src, png_bytes).unwrap();

    state_a
        .vault
        .register_game(RegisterGameRequest {
            game_id: "solo-rpg".into(),
            display_name: "Solo RPG".into(),
            install_root: solo_dir.clone(),
            executable_rel: "Solo.exe".into(),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })
        .unwrap();
    set_cover_file_inner(&state_a, "solo-rpg", &cover_src.to_string_lossy()).unwrap();
    save_manual_rule_inner(
        &state_a,
        "solo-rpg",
        vec![ScopeRule::File(FileScopeRule {
            id: "save".into(),
            root: "<gameRoot>/save".into(),
            policy: FileScopePolicy::WholeSubtree,
            include: vec![],
            exclude: vec![],
            max_file_bytes: 64 * 1024 * 1024,
            max_file_count: 1000,
        })],
    )
    .unwrap();
    state_a
        .vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "solo-rpg".into(),
            kind: SnapshotKind::Manual,
            device_id: "dev-a".into(),
            note: Some("solo baseline".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap();

    // Steam 游戏 1（机器 B 的 Steam 库里已经装好）与 Steam 游戏 2（机器 B 尚未安装）
    let steam_a1 = tmp.path().join("MachineA/Steam/Game1");
    let steam_a2 = tmp.path().join("MachineA/Steam/Game2");
    fs::create_dir_all(&steam_a1).unwrap();
    fs::create_dir_all(&steam_a2).unwrap();
    fs::write(steam_a1.join("Stolen.exe"), b"MZ-steam1").unwrap();
    fs::write(steam_a2.join("UninstalledSteam.exe"), b"MZ-steam2").unwrap();

    state_a
        .vault
        .register_game(RegisterGameRequest {
            game_id: "probably-stolen".into(),
            display_name: "Probably Stolen".into(),
            install_root: steam_a1,
            executable_rel: "Stolen.exe".into(),
            platform_source: PlatformSource::Steam,
            platform_app_id: Some("123456".into()),
        })
        .unwrap();
    state_a
        .vault
        .register_game(RegisterGameRequest {
            game_id: "other-steam".into(),
            display_name: "Other Steam".into(),
            install_root: steam_a2,
            executable_rel: "UninstalledSteam.exe".into(),
            platform_source: PlatformSource::Steam,
            platform_app_id: Some("654321".into()),
        })
        .unwrap();

    // 同步存档、发布目录、上传单机纯净本体
    let (storage_a, codec_a) = state_a.get_or_open_plain_remote("cloud-1").unwrap();
    let coord_a = SyncCoordinator::new(
        "cloud-1",
        state_a.vault.clone(),
        storage_a,
        codec_a,
        state_a.device_identity(),
    );
    coord_a.sync_game_auto("solo-rpg", "main").await.unwrap();
    coord_a.publish_device_catalog().await.unwrap();
    let manifest = package_game_inner(&state_a, "cloud-1", "solo-rpg")
        .await
        .unwrap();

    // --- 机器 B：全新空库 + 本机 Steam 已装好 Probably Stolen (123456) ---
    let state_b = DesktopAppState::initialize(tmp.path().join("machine-b")).unwrap();
    let b_managed = tmp.path().join("MachineB/ManagedGames");
    state_b.settings.lock().unwrap().managed_library_root =
        Some(b_managed.to_string_lossy().into_owned());
    bind_remote(&state_b);

    let b_steam_root = tmp.path().join("MachineB/Steam");
    let b_steam_game_dir = b_steam_root.join("steamapps/common/Probably Stolen");
    fs::create_dir_all(&b_steam_game_dir).unwrap();
    fs::write(b_steam_game_dir.join("Stolen.exe"), b"MZ-steam1-b").unwrap();
    fs::write(
        b_steam_root.join("steamapps/appmanifest_123456.acf"),
        "\"AppState\"\n{\n\t\"appid\"\t\t\"123456\"\n\t\"name\"\t\t\"Probably Stolen\"\n\t\"installdir\"\t\t\"Probably Stolen\"\n}\n",
    )
    .unwrap();

    // 1. 登录云端后执行自动水合：全部 3 款云端游戏秒级入库
    let rep = hydrate_cloud_library_inner(
        None,
        &state_b,
        "cloud-1",
        true,
        Some(std::slice::from_ref(&b_steam_root)),
    )
    .await
    .unwrap();
    assert_eq!(rep.total_cloud_games, 3);
    assert_eq!(rep.newly_registered, 3);
    assert_eq!(rep.steam_auto_matched, 1);
    assert_eq!(rep.rules_imported, 1);
    assert_eq!(rep.body_games_count, 1);

    // 1a. 单机托管游戏进入「未安装」归档态，规则已自动导入、封面已拉回
    let wb_solo = get_workbench_inner(&state_b, "solo-rpg").unwrap();
    assert!(!wb_solo.local_body_present);
    assert_eq!(wb_solo.game.platform_source, "managed_body");
    assert!(wb_solo.active_rule.is_some());
    assert!(get_cover_inner(&state_b, "solo-rpg").unwrap().is_some());

    // 1b. 本机 Steam 已装的游戏自动原地匹配就绪（local_body_present=true）
    let wb_steam1 = get_workbench_inner(&state_b, "probably-stolen").unwrap();
    assert!(wb_steam1.local_body_present);
    assert_eq!(wb_steam1.game.install_root, b_steam_game_dir);

    // 1c. 本机未装的 Steam 游戏以空 install_root 进入「未安装」占位态
    let wb_steam2 = get_workbench_inner(&state_b, "other-steam").unwrap();
    assert!(!wb_steam2.local_body_present);
    assert!(wb_steam2.game.install_root.as_os_str().is_empty());

    // 2. 二次水合严格幂等（0 重复注册、不覆写任何本地路径）
    let rep2 = hydrate_cloud_library_inner(
        None,
        &state_b,
        "cloud-1",
        false,
        Some(&[b_steam_root]),
    )
    .await
    .unwrap();
    assert_eq!(rep2.newly_registered, 0);
    assert_eq!(rep2.steam_auto_matched, 0);

    // 3. 在机器 B 直接原地一键安装单机游戏 -> 恢复本体与 <gameRoot>/save 存档，瞬间变可启动！
    let installed = install_remote_body_inner(
        &state_b,
        "cloud-1",
        "solo-rpg",
        &manifest.version_id,
        None,
    )
    .await
    .unwrap();
    assert!(installed.saves_restored);
    assert_eq!(
        fs::read(b_managed.join("solo-rpg/save/slot1.sav")).unwrap(),
        b"solo-progress-v1"
    );
    let wb_solo_after = get_workbench_inner(&state_b, "solo-rpg").unwrap();
    assert!(wb_solo_after.local_body_present);
}
