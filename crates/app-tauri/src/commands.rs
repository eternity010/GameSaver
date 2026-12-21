use crate::daemon_bridge::DaemonBridgeCommand;
use crate::error::AppErrorPayload;
use crate::events::{
    emit_event, EVENT_DAEMON_STATUS_CHANGED, EVENT_SYNC_COMPLETED, EVENT_SYNC_CONFLICT_DETECTED,
    EVENT_SYNC_TRANSFER_PROGRESS, EVENT_VAULT_WORKSPACE_CHANGED,
};
use crate::state::{ActiveRemoteClient, AppSettings, DaemonStatusView, DesktopAppState, StoredRemoteConfig};
use gamesaver_body_archive_ext::{BodyArchiveService, BodyInstallReport, RemoteBodyManifest};
use gamesaver_rule_engine::{
    discover_games_in_dir, inspect_single_game_dir, GameProbeInput, LudusaviCodec, PlatformSource,
    RecognitionOutcome, SaveRuleDocument,
};
use gamesaver_save_vault::{
    BranchInfo, CommitSnapshotRequest, GameRecord, GcReport, RegisterGameRequest, RestoreReport,
    RetentionPolicy, RuleSuggestionRecord, ScrubReport, SnapshotDiff, SnapshotKind,
    SnapshotSummary, SyncRemoteRecord, WorkspaceDiff,
};
use gamesaver_session_runtime::{ActiveSessionView, LaunchOptions, LaunchOutcome};
use gamesaver_sync_engine::{
    build_baidu_authorize_url, exchange_baidu_oauth_code, init_or_open_remote_repo,
    BaiduOAuthToken, ConflictComparisonView, ConflictResolutionChoice, ConflictResolutionResult,
    KdfParams, RepoMetadata, SyncCoordinator, SyncExecutionOutcome, SyncExecutionReport,
    SyncStatusReport, VaultBodyExclusionProvider, DEFAULT_BAIDU_OAUTH_BASE,
    DEFAULT_BAIDU_REDIRECT_URI,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, State};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameListItem {
    pub game_id: String,
    pub display_name: String,
    pub install_root: String,
    pub executable_rel: String,
    pub platform_source: String,
    pub platform_app_id: Option<String>,
    pub active_branch: String,
    pub head_snapshot_id: Option<String>,
    pub has_active_rule: bool,
    pub pending_suggestion_count: usize,
    pub has_conflict_branch: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannedGamePreview {
    pub suggested_game_id: String,
    pub display_name: String,
    pub install_root: String,
    pub executable_rel: String,
    pub platform_source: PlatformSource,
    pub platform_app_id: Option<String>,
    pub recognition: RecognitionOutcome,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterGameInput {
    pub game_id: String,
    pub display_name: String,
    pub install_root: String,
    pub executable_rel: String,
    pub platform_source: PlatformSource,
    pub platform_app_id: Option<String>,
    pub initial_rule: Option<SaveRuleDocument>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchSyncSummary {
    pub remote_id: String,
    pub remote_name: String,
    pub remote_driver: String,
    pub remote_tip_id: Option<String>,
    pub last_synced_at: i64,
    pub in_sync_with_head: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameWorkbenchBundle {
    pub game: GameRecord,
    pub active_rule: Option<SaveRuleDocument>,
    pub pending_suggestions: Vec<RuleSuggestionRecord>,
    pub branches: Vec<BranchInfo>,
    pub snapshots: Vec<SnapshotSummary>,
    pub workspace_diff: Option<WorkspaceDiff>,
    pub sync_refs: Vec<BranchSyncSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyAndGcResult {
    pub gc: Option<GcReport>,
    pub scrub: ScrubReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncRemoteSummary {
    pub remote_id: String,
    pub name: String,
    pub driver: String,
    pub e2e_enabled: bool,
    pub e2e_unlocked: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConfigInput {
    pub remote_id: Option<String>,
    pub name: String,
    pub driver: String,
    pub config: StoredRemoteConfig,
    pub e2e_enabled: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnlockE2eResult {
    pub unlocked: bool,
    pub recovery_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestInfoView {
    pub entry_count: usize,
    pub etag: Option<String>,
    pub compiled_at: i64,
}

fn derive_slug(name: &str) -> String {
    let raw: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let parts: Vec<&str> = raw.split('-').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        format!("game-{}", &uuid::Uuid::new_v4().to_string()[..8])
    } else {
        parts.join("-")
    }
}

// =========================================================================
// Library Commands
// =========================================================================

#[tauri::command]
pub fn library_list_games(
    state: State<'_, DesktopAppState>,
) -> Result<Vec<GameListItem>, AppErrorPayload> {
    let games = state.vault.list_games()?;
    let mut out = Vec::with_capacity(games.len());
    for g in games {
        let has_active_rule = state.vault.get_active_rule(&g.game_id).is_ok();
        let pending_suggestion_count = state
            .vault
            .list_rule_suggestions(Some(&g.game_id), true)
            .map(|v| v.len())
            .unwrap_or(0);
        let has_conflict_branch = state
            .vault
            .list_branches(&g.game_id)
            .map(|bs| bs.iter().any(|b| b.is_conflict))
            .unwrap_or(false);
        out.push(GameListItem {
            game_id: g.game_id,
            display_name: g.display_name,
            install_root: g.install_root.to_string_lossy().into_owned(),
            executable_rel: g.executable_rel.to_string_lossy().replace('\\', "/"),
            platform_source: g.platform_source,
            platform_app_id: g.platform_app_id,
            active_branch: g.active_branch,
            head_snapshot_id: g.head_snapshot_id,
            has_active_rule,
            pending_suggestion_count,
            has_conflict_branch,
            updated_at: g.updated_at,
        });
    }
    Ok(out)
}

#[tauri::command]
pub fn library_scan_directory(
    state: State<'_, DesktopAppState>,
    dir: String,
) -> Result<Vec<ScannedGamePreview>, AppErrorPayload> {
    let discovered = discover_games_in_dir(&PathBuf::from(dir.trim()))?;
    let mut previews = Vec::with_capacity(discovered.len());
    for g in discovered {
        let suggested_game_id = derive_slug(&g.display_name);
        let recognition = state.engine.probe(&GameProbeInput {
            game_id: suggested_game_id.clone(),
            install_root: g.install_root.clone(),
            executable_rel: g.executable_rel.clone(),
            display_name: Some(g.display_name.clone()),
            platform_source: g.platform_source,
            platform_app_id: g.platform_app_id.clone(),
        })?;
        previews.push(ScannedGamePreview {
            suggested_game_id,
            display_name: g.display_name,
            install_root: g.install_root.to_string_lossy().into_owned(),
            executable_rel: g.executable_rel.to_string_lossy().replace('\\', "/"),
            platform_source: g.platform_source,
            platform_app_id: g.platform_app_id,
            recognition,
        });
    }
    Ok(previews)
}

fn infer_steam_metadata_for_game_dir(install_root: &std::path::Path) -> Option<(String, String)> {
    let dir_name = install_root.file_name()?.to_str()?;
    let common_dir = install_root.parent()?;
    if !common_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("common"))
    {
        return None;
    }
    let steamapps_dir = common_dir.parent()?;
    if !steamapps_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))
    {
        return None;
    }
    let entries = std::fs::read_dir(steamapps_dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !(fname.starts_with("appmanifest_") && fname.ends_with(".acf")) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&p) else {
            continue;
        };
        let mut appid = None;
        let mut name = None;
        let mut installdir = None;
        for line in content.lines() {
            let mut parts = line.split('"');
            let _ = parts.next();
            let key = parts.next();
            let _ = parts.next();
            let val = parts.next();
            if let (Some(k), Some(v)) = (key, val) {
                match k {
                    "appid" => appid = Some(v.to_string()),
                    "name" => name = Some(v.to_string()),
                    "installdir" => installdir = Some(v.to_string()),
                    _ => {}
                }
            }
        }
        if installdir
            .as_deref()
            .is_some_and(|d| d.eq_ignore_ascii_case(dir_name))
        {
            if let Some(id) = appid {
                return Some((id, name.unwrap_or_else(|| dir_name.to_string())));
            }
        }
    }
    None
}

fn infer_root_and_exe_rel(exe_path: &std::path::Path) -> Result<(PathBuf, PathBuf), AppErrorPayload> {
    let parent = exe_path
        .parent()
        .ok_or_else(|| AppErrorPayload::validation("无法解析可执行文件所在目录"))?;
    let file_name = exe_path
        .file_name()
        .ok_or_else(|| AppErrorPayload::validation("无效可执行文件名"))?;

    // 兼容 Unreal / 多层子目录结构：<GameRoot>/Binaries/Win64/Game-Win64-Shipping.exe
    let parent_name = parent.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if (parent_name.eq_ignore_ascii_case("Win64") || parent_name.eq_ignore_ascii_case("Win32"))
        && parent
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("Binaries"))
    {
        if let Some(game_root) = parent.parent().and_then(|p| p.parent()) {
            if let Ok(rel) = exe_path.strip_prefix(game_root) {
                return Ok((game_root.to_path_buf(), rel.to_path_buf()));
            }
        }
    }
    Ok((parent.to_path_buf(), PathBuf::from(file_name)))
}

pub fn probe_single_path(
    state: &DesktopAppState,
    path: &std::path::Path,
) -> Result<ScannedGamePreview, AppErrorPayload> {
    let (install_root, exe_rel, discovered) = if path.is_file() {
        let is_exe = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
        if !is_exe {
            return Err(AppErrorPayload::validation(format!(
                "请拖入或选择游戏 .exe 启动文件或游戏目录（不支持 {}）",
                path.file_name().and_then(|n| n.to_str()).unwrap_or("该文件")
            )));
        }
        let (root, rel) = infer_root_and_exe_rel(path)?;
        let disc = inspect_single_game_dir(&root, None, None)?;
        (root, rel, disc)
    } else if path.is_dir() {
        let disc = inspect_single_game_dir(path, None, None)?
            .ok_or_else(|| AppErrorPayload::validation("目录中未找到游戏可执行文件"))?;
        (disc.install_root.clone(), disc.executable_rel.clone(), Some(disc))
    } else {
        return Err(AppErrorPayload::validation(format!(
            "路径不存在：{}",
            path.display()
        )));
    };

    let steam_meta = infer_steam_metadata_for_game_dir(&install_root);
    let display_name = steam_meta
        .as_ref()
        .map(|(_, name)| name.clone())
        .or_else(|| discovered.as_ref().map(|d| d.display_name.clone()))
        .or_else(|| {
            install_root
                .file_name()
                .and_then(|n| n.to_str())
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| "Unknown Game".to_string());
    let platform_source = if steam_meta.is_some() {
        PlatformSource::Steam
    } else {
        discovered
            .as_ref()
            .map(|d| d.platform_source)
            .unwrap_or(PlatformSource::Local)
    };
    let platform_app_id = steam_meta
        .map(|(id, _)| id)
        .or_else(|| discovered.and_then(|d| d.platform_app_id));
    let suggested_game_id = derive_slug(&display_name);

    let recognition = state.engine.probe(&GameProbeInput {
        game_id: suggested_game_id.clone(),
        install_root: install_root.clone(),
        executable_rel: exe_rel.clone(),
        display_name: Some(display_name.clone()),
        platform_source,
        platform_app_id: platform_app_id.clone(),
    })?;

    Ok(ScannedGamePreview {
        suggested_game_id,
        display_name,
        install_root: install_root.to_string_lossy().into_owned(),
        executable_rel: exe_rel.to_string_lossy().replace('\\', "/"),
        platform_source,
        platform_app_id,
        recognition,
    })
}

#[tauri::command]
pub fn library_probe_single(
    state: State<'_, DesktopAppState>,
    target: String,
) -> Result<ScannedGamePreview, AppErrorPayload> {
    probe_single_path(&state, &PathBuf::from(target.trim()))
}

#[tauri::command]
pub fn library_probe_paths(
    state: State<'_, DesktopAppState>,
    paths: Vec<String>,
) -> Result<Vec<ScannedGamePreview>, AppErrorPayload> {
    probe_paths_inner(&state, &paths)
}

pub fn probe_paths_inner(
    state: &DesktopAppState,
    paths: &[String],
) -> Result<Vec<ScannedGamePreview>, AppErrorPayload> {
    use std::collections::HashSet;

    let mut previews = Vec::new();
    let mut seen = HashSet::<(String, String)>::new();
    let mut last_err: Option<AppErrorPayload> = None;

    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if path.is_file() {
            match probe_single_path(&state, &path) {
                Ok(p) => {
                    let key = (
                        p.install_root.to_ascii_lowercase(),
                        p.executable_rel.to_ascii_lowercase(),
                    );
                    if seen.insert(key) {
                        previews.push(p);
                    }
                }
                Err(e) => last_err = Some(e),
            }
        } else if path.is_dir() {
            // 先按单游戏目录探查；若非单游戏目录则按游戏库/合集目录批量扫描
            if let Ok(p) = probe_single_path(&state, &path) {
                let key = (
                    p.install_root.to_ascii_lowercase(),
                    p.executable_rel.to_ascii_lowercase(),
                );
                if seen.insert(key) {
                    previews.push(p);
                }
                continue;
            }
            match discover_games_in_dir(&path) {
                Ok(discovered) => {
                    for g in discovered {
                        let suggested_game_id = derive_slug(&g.display_name);
                        let Ok(recognition) = state.engine.probe(&GameProbeInput {
                            game_id: suggested_game_id.clone(),
                            install_root: g.install_root.clone(),
                            executable_rel: g.executable_rel.clone(),
                            display_name: Some(g.display_name.clone()),
                            platform_source: g.platform_source,
                            platform_app_id: g.platform_app_id.clone(),
                        }) else {
                            continue;
                        };
                        let preview = ScannedGamePreview {
                            suggested_game_id,
                            display_name: g.display_name,
                            install_root: g.install_root.to_string_lossy().into_owned(),
                            executable_rel: g.executable_rel.to_string_lossy().replace('\\', "/"),
                            platform_source: g.platform_source,
                            platform_app_id: g.platform_app_id,
                            recognition,
                        };
                        let key = (
                            preview.install_root.to_ascii_lowercase(),
                            preview.executable_rel.to_ascii_lowercase(),
                        );
                        if seen.insert(key) {
                            previews.push(preview);
                        }
                    }
                }
                Err(e) => last_err = Some(e.into()),
            }
        }
    }

    if previews.is_empty() {
        if let Some(err) = last_err {
            return Err(err);
        }
        return Err(AppErrorPayload::validation(
            "未在拖入的路径中识别到游戏启动程序（请拖入 .exe 或游戏目录）",
        ));
    }
    Ok(previews)
}

#[tauri::command]
pub fn library_register_games(
    state: State<'_, DesktopAppState>,
    items: Vec<RegisterGameInput>,
) -> Result<Vec<GameRecord>, AppErrorPayload> {
    let mut records = Vec::with_capacity(items.len());
    for item in items {
        let record = state.vault.register_game(RegisterGameRequest {
            game_id: item.game_id.clone(),
            display_name: item.display_name,
            install_root: PathBuf::from(item.install_root),
            executable_rel: PathBuf::from(item.executable_rel),
            platform_source: item.platform_source,
            platform_app_id: item.platform_app_id,
        })?;
        if let Some(rule) = item.initial_rule {
            state.vault.set_active_rule(&item.game_id, rule)?;
        }
        records.push(record);
    }
    state.sync_daemon_watchlist();
    Ok(records)
}

#[tauri::command]
pub fn library_update_install_root(
    state: State<'_, DesktopAppState>,
    game_id: String,
    new_root: String,
) -> Result<(), AppErrorPayload> {
    state
        .vault
        .update_game_install_root(&game_id, &PathBuf::from(new_root.trim()))?;
    state.sync_daemon_watchlist();
    Ok(())
}

// =========================================================================
// Vault & Branch Workbench Commands
// =========================================================================

#[tauri::command]
pub fn vault_get_workbench(
    state: State<'_, DesktopAppState>,
    game_id: String,
) -> Result<GameWorkbenchBundle, AppErrorPayload> {
    let game = state.vault.get_game(&game_id)?;
    let active_rule = state.vault.get_active_rule(&game_id).ok();
    let pending_suggestions = state.vault.list_rule_suggestions(Some(&game_id), true)?;
    let branches = state.vault.list_branches(&game_id)?;
    let snapshots = state
        .vault
        .list_snapshots(&game_id, Some(&game.active_branch), 100)?;
    let workspace_diff = if active_rule.is_some() {
        state.vault.inspect_workspace_diff(&game_id).ok()
    } else {
        None
    };
    let sync_refs = state
        .vault
        .list_sync_refs_for_game(&game_id, &game.active_branch)?
        .into_iter()
        .map(|sr| {
            let in_sync_with_head = game.head_snapshot_id.is_some()
                && sr.remote_tip_id.as_deref() == game.head_snapshot_id.as_deref();
            BranchSyncSummary {
                remote_id: sr.remote_id,
                remote_name: sr.remote_name,
                remote_driver: sr.remote_driver,
                remote_tip_id: sr.remote_tip_id,
                last_synced_at: sr.last_synced_at,
                in_sync_with_head,
            }
        })
        .collect();

    Ok(GameWorkbenchBundle {
        game,
        active_rule,
        pending_suggestions,
        branches,
        snapshots,
        workspace_diff,
        sync_refs,
    })
}

#[tauri::command]
pub fn vault_commit_snapshot(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    game_id: String,
    note: Option<String>,
    pin: Option<bool>,
    force: Option<bool>,
) -> Result<Option<SnapshotSummary>, AppErrorPayload> {
    let device_id = state.device_identity().device_id;
    let summary = state.vault.commit_snapshot(CommitSnapshotRequest {
        game_id: game_id.clone(),
        kind: SnapshotKind::Manual,
        device_id,
        note,
        skip_if_unchanged: !force.unwrap_or(false),
        pinned: pin.unwrap_or(false),
    })?;
    if let Some(s) = &summary {
        emit_event(
            &app,
            EVENT_VAULT_WORKSPACE_CHANGED,
            serde_json::json!({
                "gameId": game_id,
                "headSnapshotId": s.snapshot_id,
                "activeBranch": s.branch_name,
            }),
        );
    }
    Ok(summary)
}

#[tauri::command]
pub fn vault_list_snapshots(
    state: State<'_, DesktopAppState>,
    game_id: String,
    branch: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<SnapshotSummary>, AppErrorPayload> {
    Ok(state
        .vault
        .list_snapshots(&game_id, branch.as_deref(), limit.unwrap_or(100))?)
}

#[tauri::command]
pub fn vault_diff_snapshots(
    state: State<'_, DesktopAppState>,
    from_id: String,
    to_id: String,
) -> Result<SnapshotDiff, AppErrorPayload> {
    Ok(state.vault.diff_snapshots(&from_id, &to_id)?)
}

#[tauri::command]
pub fn vault_create_branch(
    state: State<'_, DesktopAppState>,
    game_id: String,
    name: String,
    from_snapshot_id: Option<String>,
) -> Result<(), AppErrorPayload> {
    state
        .vault
        .create_branch(&game_id, &name, from_snapshot_id.as_deref())?;
    Ok(())
}

#[tauri::command]
pub fn vault_switch_branch(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    game_id: String,
    target_branch: String,
) -> Result<RestoreReport, AppErrorPayload> {
    let report = state.vault.switch_branch(&game_id, &target_branch)?;
    emit_event(
        &app,
        EVENT_VAULT_WORKSPACE_CHANGED,
        serde_json::json!({
            "gameId": game_id,
            "headSnapshotId": report.restored_snapshot_id,
            "activeBranch": report.active_branch,
        }),
    );
    Ok(report)
}

#[tauri::command]
pub fn vault_restore_snapshot(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    game_id: String,
    snapshot_id: String,
) -> Result<RestoreReport, AppErrorPayload> {
    let report = state.vault.restore_snapshot(&game_id, &snapshot_id)?;
    emit_event(
        &app,
        EVENT_VAULT_WORKSPACE_CHANGED,
        serde_json::json!({
            "gameId": game_id,
            "headSnapshotId": report.restored_snapshot_id,
            "activeBranch": report.active_branch,
        }),
    );
    Ok(report)
}

#[tauri::command]
pub fn vault_apply_rule(
    state: State<'_, DesktopAppState>,
    game_id: String,
    rule_yaml: String,
    suggestion_id: Option<String>,
) -> Result<String, AppErrorPayload> {
    let rid = if let Some(sid) = suggestion_id {
        if rule_yaml.trim().is_empty() {
            state.vault.accept_rule_suggestion(&sid)?
        } else {
            let doc: SaveRuleDocument = serde_yaml::from_str(&rule_yaml)
                .map_err(|e| AppErrorPayload::validation(format!("规则 YAML 无效：{e}")))?;
            let id = state.vault.set_active_rule(&game_id, doc)?;
            let _ = state.vault.dismiss_rule_suggestion(&sid);
            id
        }
    } else {
        let doc: SaveRuleDocument = serde_yaml::from_str(&rule_yaml)
            .map_err(|e| AppErrorPayload::validation(format!("规则 YAML 无效：{e}")))?;
        state.vault.set_active_rule(&game_id, doc)?
    };
    state.sync_daemon_watchlist();
    Ok(rid)
}

#[tauri::command]
pub fn vault_dismiss_suggestion(
    state: State<'_, DesktopAppState>,
    suggestion_id: String,
) -> Result<(), AppErrorPayload> {
    state.vault.dismiss_rule_suggestion(&suggestion_id)?;
    Ok(())
}

#[tauri::command]
pub fn vault_export_ludusavi_yaml(
    state: State<'_, DesktopAppState>,
    game_id: String,
) -> Result<String, AppErrorPayload> {
    let game = state.vault.get_game(&game_id)?;
    let rule = state.vault.get_active_rule(&game_id)?;
    Ok(LudusaviCodec::to_ludusavi_yaml(&game.display_name, &rule)?)
}

#[tauri::command]
pub fn vault_set_steam_id_override(
    state: State<'_, DesktopAppState>,
    game_id: String,
    steam_id: Option<String>,
) -> Result<(), AppErrorPayload> {
    state
        .vault
        .set_steam_id_override(&game_id, steam_id.as_deref())?;
    Ok(())
}

#[tauri::command]
pub fn vault_verify_and_gc(
    state: State<'_, DesktopAppState>,
    game_id: Option<String>,
    run_gc: bool,
    policy: Option<RetentionPolicy>,
) -> Result<VerifyAndGcResult, AppErrorPayload> {
    let gc = if run_gc {
        let p = policy.unwrap_or_else(|| state.settings.lock().unwrap().retention_policy.clone());
        Some(state.vault.prune_and_gc(p)?)
    } else {
        None
    };
    let scrub = state.vault.scrub_verify(game_id.as_deref())?;
    Ok(VerifyAndGcResult { gc, scrub })
}

// =========================================================================
// Session Commands
// =========================================================================

#[tauri::command]
pub fn session_launch_game(
    state: State<'_, DesktopAppState>,
    game_id: String,
    bypass_conflict_check: Option<bool>,
) -> Result<serde_json::Value, AppErrorPayload> {
    let conflict_branches: Vec<String> = state
        .vault
        .list_branches(&game_id)?
        .into_iter()
        .filter(|b| b.is_conflict)
        .map(|b| b.branch_name)
        .collect();

    let mut orch = state.orchestrator.lock().unwrap();
    let outcome = orch.launch_game(
        &game_id,
        LaunchOptions {
            extra_args: Vec::new(),
            pending_conflict_branches: conflict_branches,
            bypass_conflict_check: bypass_conflict_check.unwrap_or(false),
        },
    )?;

    match outcome {
        LaunchOutcome::Started {
            session_id,
            pid,
            pre_launch_snapshot,
            attach_command,
        } => {
            state.send_daemon_message(attach_command);
            Ok(serde_json::json!({
                "kind": "started",
                "sessionId": session_id,
                "pid": pid,
                "preLaunchSnapshot": pre_launch_snapshot,
            }))
        }
        LaunchOutcome::BlockedByCloudConflict {
            game_id,
            conflict_branches,
        } => Ok(serde_json::json!({
            "kind": "blocked_by_cloud_conflict",
            "gameId": game_id,
            "conflictBranches": conflict_branches,
        })),
    }
}

#[tauri::command]
pub fn session_list_active(
    state: State<'_, DesktopAppState>,
) -> Result<Vec<ActiveSessionView>, AppErrorPayload> {
    Ok(state.orchestrator.lock().unwrap().list_active_sessions())
}

// =========================================================================
// Sync Commands
// =========================================================================

#[tauri::command]
pub fn sync_list_remotes(
    state: State<'_, DesktopAppState>,
) -> Result<Vec<SyncRemoteSummary>, AppErrorPayload> {
    let records = state.vault.list_sync_remotes()?;
    let active = state.active_remotes.lock().unwrap();
    Ok(records
        .into_iter()
        .map(|r| {
            let unlocked = !r.e2e_enabled
                || active
                    .get(&r.remote_id)
                    .map(|a| a.e2e_unlocked)
                    .unwrap_or(false);
            SyncRemoteSummary {
                remote_id: r.remote_id,
                name: r.name,
                driver: r.driver,
                e2e_enabled: r.e2e_enabled,
                e2e_unlocked: unlocked,
                enabled: r.enabled,
            }
        })
        .collect())
}

#[tauri::command]
pub fn sync_save_remote(
    state: State<'_, DesktopAppState>,
    input: RemoteConfigInput,
) -> Result<SyncRemoteSummary, AppErrorPayload> {
    let remote_id = input
        .remote_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let sealed = state.seal_remote_config(&input.config)?;
    let rec = SyncRemoteRecord {
        remote_id: remote_id.clone(),
        name: input.name.clone(),
        driver: input.driver.clone(),
        config_encrypted: sealed,
        e2e_enabled: input.e2e_enabled,
        enabled: input.enabled,
    };
    state.vault.upsert_sync_remote(&rec)?;
    state.active_remotes.lock().unwrap().remove(&remote_id);

    Ok(SyncRemoteSummary {
        remote_id,
        name: input.name,
        driver: input.driver,
        e2e_enabled: input.e2e_enabled,
        e2e_unlocked: !input.e2e_enabled,
        enabled: input.enabled,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteHealthView {
    pub reachable: bool,
    pub repo_initialized: bool,
    pub repo_e2e_enabled: Option<bool>,
    pub mode_mismatch: bool,
    pub entry_count: usize,
    pub message: String,
}

#[tauri::command]
pub fn sync_delete_remote(
    state: State<'_, DesktopAppState>,
    remote_id: String,
) -> Result<(), AppErrorPayload> {
    state.vault.delete_sync_remote(&remote_id)?;
    state.active_remotes.lock().unwrap().remove(&remote_id);
    Ok(())
}

#[tauri::command]
pub async fn sync_test_remote(
    state: State<'_, DesktopAppState>,
    remote_id: String,
) -> Result<RemoteHealthView, AppErrorPayload> {
    let rec = state
        .vault
        .list_sync_remotes()?
        .into_iter()
        .find(|r| r.remote_id == remote_id)
        .ok_or_else(|| AppErrorPayload::validation(format!("远端 `{remote_id}` 不存在")))?;
    let storage = state.build_storage_from_record(&rec)?;
    let entries = storage.list("").await?;
    let repo_path = "gamesaver-v2/repo.json";
    if storage.head(repo_path).await?.is_some() {
        let raw = storage.read(repo_path).await?;
        let meta: RepoMetadata = serde_json::from_slice(&raw)
            .map_err(|e| AppErrorPayload::internal(format!("远端 repo.json 解析失败：{e}")))?;
        let mismatch = meta.e2e_enabled != rec.e2e_enabled;
        let msg = if mismatch {
            if meta.e2e_enabled {
                "连接正常，但云端目录已有加密仓库标记 (repo.json)，与当前明文模式冲突；可点击「重置云端标记」切换为明文"
            } else {
                "连接正常，但云端目录已有明文仓库标记 (repo.json)，与当前加密模式冲突"
            }
        } else if meta.e2e_enabled {
            "连接正常，云端 E2E 加密仓库已就绪"
        } else {
            "连接正常，云端明文仓库已就绪"
        };
        return Ok(RemoteHealthView {
            reachable: true,
            repo_initialized: true,
            repo_e2e_enabled: Some(meta.e2e_enabled),
            mode_mismatch: mismatch,
            entry_count: entries.len(),
            message: msg.to_string(),
        });
    }
    Ok(RemoteHealthView {
        reachable: true,
        repo_initialized: false,
        repo_e2e_enabled: None,
        mode_mismatch: false,
        entry_count: entries.len(),
        message: "连接正常，远端目录尚未初始化仓库（首次同步时将自动创建）".to_string(),
    })
}

#[tauri::command]
pub async fn sync_reset_remote_repo(
    state: State<'_, DesktopAppState>,
    remote_id: String,
) -> Result<(), AppErrorPayload> {
    let rec = state
        .vault
        .list_sync_remotes()?
        .into_iter()
        .find(|r| r.remote_id == remote_id)
        .ok_or_else(|| AppErrorPayload::validation(format!("远端 `{remote_id}` 不存在")))?;
    let storage = state.build_storage_from_record(&rec)?;
    storage.delete("gamesaver-v2/repo.json").await?;
    state.active_remotes.lock().unwrap().remove(&remote_id);
    Ok(())
}

#[tauri::command]
pub async fn sync_baidu_oauth_authorize(
    app: AppHandle,
    app_key: String,
    secret_key: String,
    redirect_uri: Option<String>,
) -> Result<BaiduOAuthToken, AppErrorPayload> {
    use tauri_plugin_opener::OpenerExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let ak = app_key.trim().to_string();
    let sk = secret_key.trim().to_string();
    if ak.is_empty() || sk.is_empty() {
        return Err(AppErrorPayload::validation("百度 AppKey 和 SecretKey 不能为空"));
    }
    let redirect = redirect_uri
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_BAIDU_REDIRECT_URI)
        .to_string();

    let (bind_addr, expected_path) = parse_loopback_redirect(&redirect)?;
    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .map_err(|e| {
            AppErrorPayload::new(
                "OAUTH_PORT_BUSY",
                format!("无法监听本地回调地址 {bind_addr}（{e}），请关闭占用端口的程序或改用 oob 手动授权码"),
                true,
                None,
            )
        })?;

    let auth_url = build_baidu_authorize_url(&ak, &redirect)?;
    app.opener()
        .open_url(&auth_url, None::<&str>)
        .map_err(|e| AppErrorPayload::internal(format!("打开系统浏览器失败：{e}")))?;

    let code = tokio::time::timeout(std::time::Duration::from_secs(180), async {
        loop {
            let (mut sock, _) = listener
                .accept()
                .await
                .map_err(|e| AppErrorPayload::internal(format!("监听 OAuth 回调失败：{e}")))?;
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let target = first_line.split_whitespace().nth(1).unwrap_or("");
            let (path, qs) = target.split_once('?').unwrap_or((target, ""));
            if path != expected_path {
                let _ = sock
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                continue;
            }

            let mut code_opt: Option<String> = None;
            let mut err_opt: Option<String> = None;
            for pair in qs.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    if k == "code" {
                        code_opt = Some(percent_decode(v));
                    } else if k == "error" || k == "error_description" {
                        err_opt = Some(percent_decode(v));
                    }
                }
            }

            let html = if code_opt.is_some() {
                "<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\"><title>GameSaver 授权成功</title><body style=\"background:#0b1018;color:#e2e8f0;font-family:'Microsoft YaHei UI',sans-serif;display:flex;align-items:center;justify-content:center;height:100vh;margin:0\"><div style=\"background:#141d2b;border:1px solid #334155;border-radius:12px;padding:28px 36px;text-align:center\"><h2 style=\"color:#22c55e;margin:0 0 8px\">百度网盘授权成功</h2><p style=\"color:#94a3b8;font-size:14px;margin:0\">您可以关闭此页面，返回 GameSaver 完成加密保存。</p></div></body></html>"
            } else {
                "<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\"><title>GameSaver 授权未完成</title><body style=\"background:#0b1018;color:#e2e8f0;font-family:'Microsoft YaHei UI',sans-serif;display:flex;align-items:center;justify-content:center;height:100vh;margin:0\"><div style=\"background:#141d2b;border:1px solid #f43f5e;border-radius:12px;padding:28px 36px;text-align:center\"><h2 style=\"color:#f43f5e;margin:0 0 8px\">百度网盘授权失败</h2><p style=\"color:#94a3b8;font-size:14px;margin:0\">请返回 GameSaver 查看错误详情并重试。</p></div></body></html>"
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                html.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;

            if let Some(c) = code_opt.filter(|s| !s.trim().is_empty()) {
                return Ok(c);
            }
            return Err(AppErrorPayload::validation(format!(
                "百度授权未返回授权码：{}",
                err_opt.unwrap_or_else(|| "用户取消或回调参数缺失".to_string())
            )));
        }
    })
    .await
    .map_err(|_| AppErrorPayload::new("OAUTH_TIMEOUT", "等待浏览器授权回调超时（180 秒）", true, None))??;

    Ok(exchange_baidu_oauth_code(DEFAULT_BAIDU_OAUTH_BASE, &ak, &sk, &code, &redirect).await?)
}

#[tauri::command]
pub async fn sync_baidu_oauth_exchange_code(
    app_key: String,
    secret_key: String,
    code: String,
    redirect_uri: Option<String>,
) -> Result<BaiduOAuthToken, AppErrorPayload> {
    let redirect = redirect_uri
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("oob");
    Ok(exchange_baidu_oauth_code(
        DEFAULT_BAIDU_OAUTH_BASE,
        &app_key,
        &secret_key,
        &code,
        redirect,
    )
    .await?)
}

fn parse_loopback_redirect(redirect_uri: &str) -> Result<(String, String), AppErrorPayload> {
    let rest = redirect_uri
        .strip_prefix("http://")
        .ok_or_else(|| {
            AppErrorPayload::validation(
                "一键浏览器回调地址必须以 http://127.0.0.1:<端口>/... 开头；若使用 oob 请使用手动换码",
            )
        })?;
    let (host_port, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = host_port
        .split_once(':')
        .ok_or_else(|| AppErrorPayload::validation("回调地址缺少端口号（例如 http://127.0.0.1:49173/baidu/oauth/callback）"))?;
    if host != "127.0.0.1" && !host.eq_ignore_ascii_case("localhost") {
        return Err(AppErrorPayload::validation("本地回调地址仅允许 127.0.0.1 或 localhost"));
    }
    let _port_num: u16 = port
        .parse()
        .map_err(|_| AppErrorPayload::validation("回调地址端口号无效"))?;
    Ok((format!("127.0.0.1:{port}"), path_part.to_string()))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[tauri::command]
pub async fn sync_unlock_e2e(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    passphrase: String,
) -> Result<UnlockE2eResult, AppErrorPayload> {
    let rec = state
        .vault
        .list_sync_remotes()?
        .into_iter()
        .find(|r| r.remote_id == remote_id)
        .ok_or_else(|| AppErrorPayload::validation(format!("远端 `{remote_id}` 不存在")))?;
    let storage = state.build_storage_from_record(&rec)?;
    let handle = init_or_open_remote_repo(
        storage.as_ref(),
        if rec.e2e_enabled {
            Some(passphrase.as_str())
        } else {
            None
        },
        KdfParams::production_default(),
    )
    .await?;

    let recovery_key = handle.recovery_key.map(|rk| rk.to_grouped_string());
    state.active_remotes.lock().unwrap().insert(
        remote_id,
        ActiveRemoteClient {
            storage,
            codec: handle.codec,
            e2e_unlocked: true,
        },
    );
    Ok(UnlockE2eResult {
        unlocked: true,
        recovery_key,
    })
}

#[tauri::command]
pub async fn sync_inspect_game(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
    branch: String,
) -> Result<SyncStatusReport, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
    let coord = SyncCoordinator::new(
        remote_id,
        state.vault.clone(),
        storage,
        codec,
        state.device_identity(),
    );
    Ok(coord.inspect_sync_status(&game_id, &branch).await?)
}

#[tauri::command]
pub async fn sync_run_game(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
    branch: String,
) -> Result<SyncExecutionReport, AppErrorPayload> {
    let transfer_id = uuid::Uuid::new_v4().to_string();
    emit_event(
        &app,
        EVENT_SYNC_TRANSFER_PROGRESS,
        serde_json::json!({
            "transferId": transfer_id,
            "gameId": game_id,
            "direction": "push",
            "stage": "正在连接云端并比对分支快照...",
            "doneBytes": 0,
            "totalBytes": 0,
        }),
    );

    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
    let driver_name = storage.driver_name().to_string();
    let e2e_enabled = state
        .vault
        .list_sync_remotes()?
        .into_iter()
        .find(|r| r.remote_id == remote_id)
        .map(|r| r.e2e_enabled)
        .unwrap_or(false);
    let coord = SyncCoordinator::new(
        remote_id.clone(),
        state.vault.clone(),
        storage,
        codec,
        state.device_identity(),
    );
    let report = coord.sync_game_auto(&game_id, &branch).await?;
    match &report.outcome {
        SyncExecutionOutcome::ConflictPreserved {
            conflict_branches, ..
        } => {
            if let Some(first) = conflict_branches.first() {
                emit_event(
                    &app,
                    EVENT_SYNC_CONFLICT_DETECTED,
                    serde_json::json!({
                        "gameId": game_id,
                        "localBranch": branch,
                        "conflictBranch": first,
                    }),
                );
            }
        }
        SyncExecutionOutcome::Pushed { tip_snapshot_id, .. }
        | SyncExecutionOutcome::PulledFastForward { tip_snapshot_id, .. } => {
            emit_event(
                &app,
                EVENT_SYNC_COMPLETED,
                serde_json::json!({
                    "gameId": game_id,
                    "remoteId": remote_id,
                    "tipSnapshotId": tip_snapshot_id,
                }),
            );
        }
        SyncExecutionOutcome::UpToDate => {
            if let Ok(game) = state.vault.get_game(&game_id) {
                let _ = state.vault.upsert_sync_ref(
                    &remote_id,
                    &driver_name,
                    e2e_enabled,
                    &game_id,
                    &branch,
                    game.head_snapshot_id.as_deref(),
                );
                emit_event(
                    &app,
                    EVENT_SYNC_COMPLETED,
                    serde_json::json!({
                        "gameId": game_id,
                        "remoteId": remote_id,
                        "tipSnapshotId": game.head_snapshot_id,
                    }),
                );
            }
        }
    }
    Ok(report)
}

#[tauri::command]
pub fn sync_get_conflict_comparison(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
    local_branch: String,
    conflict_branch: String,
) -> Result<ConflictComparisonView, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
    let coord = SyncCoordinator::new(
        remote_id,
        state.vault.clone(),
        storage,
        codec,
        state.device_identity(),
    );
    Ok(coord.build_conflict_comparison(&game_id, &local_branch, &conflict_branch)?)
}

#[tauri::command]
pub async fn sync_resolve_conflict(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
    local_branch: String,
    conflict_branch: String,
    choice: ConflictResolutionChoice,
) -> Result<ConflictResolutionResult, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
    let coord = SyncCoordinator::new(
        remote_id.clone(),
        state.vault.clone(),
        storage,
        codec,
        state.device_identity(),
    );
    let res = coord
        .resolve_conflict(&game_id, &local_branch, &conflict_branch, choice)
        .await?;
    emit_event(
        &app,
        EVENT_SYNC_COMPLETED,
        serde_json::json!({
            "gameId": game_id,
            "remoteId": remote_id,
            "tipSnapshotId": res.merged_snapshot_id,
        }),
    );
    Ok(res)
}

// =========================================================================
// Daemon & Settings Commands
// =========================================================================

#[tauri::command]
pub fn daemon_get_status(
    state: State<'_, DesktopAppState>,
) -> Result<DaemonStatusView, AppErrorPayload> {
    Ok(state.daemon_status.lock().unwrap().clone())
}

#[tauri::command]
pub fn daemon_reconnect(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
) -> Result<DaemonStatusView, AppErrorPayload> {
    let reconnecting = DaemonStatusView {
        status: "reconnecting".to_string(),
        ..DaemonStatusView::default()
    };
    *state.daemon_status.lock().unwrap() = reconnecting.clone();
    emit_event(&app, EVENT_DAEMON_STATUS_CHANGED, reconnecting.clone());
    state.send_daemon_command(DaemonBridgeCommand::ReconnectNow);
    Ok(reconnecting)
}

#[tauri::command]
pub fn settings_get(
    state: State<'_, DesktopAppState>,
) -> Result<(AppSettings, ManifestInfoView), AppErrorPayload> {
    let settings = state.settings.lock().unwrap().clone();
    let m = state.engine.manifest();
    Ok((
        settings,
        ManifestInfoView {
            entry_count: m.entry_count(),
            etag: m.upstream_etag.clone(),
            compiled_at: m.compiled_at,
        },
    ))
}

#[tauri::command]
pub fn settings_update(
    state: State<'_, DesktopAppState>,
    settings: AppSettings,
) -> Result<AppSettings, AppErrorPayload> {
    state.save_settings(settings)
}

// =========================================================================
// Optional Body Archive Extension Commands (ADR-007)
// =========================================================================

#[tauri::command]
pub async fn body_ext_package_game(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
) -> Result<RemoteBodyManifest, AppErrorPayload> {
    let game = state.vault.get_game(&game_id)?;
    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
    let svc = BodyArchiveService::new(
        storage,
        codec,
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    Ok(svc
        .package_and_upload(
            &game.game_id,
            &game.display_name,
            &game.install_root,
            &game.executable_rel.to_string_lossy(),
        )
        .await?)
}

#[tauri::command]
pub async fn body_ext_list_remote(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
) -> Result<Vec<RemoteBodyManifest>, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
    let svc = BodyArchiveService::new(
        storage,
        codec,
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    Ok(svc.list_remote_versions(&game_id).await?)
}

#[tauri::command]
pub async fn body_ext_install(
    state: State<'_, DesktopAppState>,
    remote_id: String,
    game_id: String,
    version_id: String,
    target_dir: String,
) -> Result<BodyInstallReport, AppErrorPayload> {
    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
    let svc = BodyArchiveService::new(
        storage,
        codec,
        Arc::new(VaultBodyExclusionProvider::new(state.vault.clone())),
    );
    Ok(svc
        .install_remote_body(&game_id, &version_id, &PathBuf::from(target_dir.trim()))
        .await?)
}
