use crate::error::AppErrorPayload;
use crate::events::{
    emit_event, EVENT_DAEMON_STATUS_CHANGED, EVENT_SYNC_COMPLETED, EVENT_SYNC_CONFLICT_DETECTED,
    EVENT_VAULT_WORKSPACE_CHANGED,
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
    init_or_open_remote_repo, ConflictComparisonView, ConflictResolutionChoice,
    ConflictResolutionResult, KdfParams, SyncCoordinator, SyncExecutionOutcome,
    SyncExecutionReport, SyncStatusReport, VaultBodyExclusionProvider,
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
pub struct GameWorkbenchBundle {
    pub game: GameRecord,
    pub active_rule: Option<SaveRuleDocument>,
    pub pending_suggestions: Vec<RuleSuggestionRecord>,
    pub branches: Vec<BranchInfo>,
    pub snapshots: Vec<SnapshotSummary>,
    pub workspace_diff: Option<WorkspaceDiff>,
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

#[tauri::command]
pub fn library_probe_single(
    state: State<'_, DesktopAppState>,
    target: String,
) -> Result<ScannedGamePreview, AppErrorPayload> {
    let path = PathBuf::from(target.trim());
    let (install_root, exe_rel, discovered) = if path.is_file() {
        let root = path
            .parent()
            .ok_or_else(|| AppErrorPayload::validation("无法解析可执行文件所在目录"))?
            .to_path_buf();
        let rel = PathBuf::from(
            path.file_name()
                .ok_or_else(|| AppErrorPayload::validation("无效可执行文件名"))?,
        );
        let disc = inspect_single_game_dir(&root, None, None)?;
        (root, rel, disc)
    } else {
        let disc = inspect_single_game_dir(&path, None, None)?
            .ok_or_else(|| AppErrorPayload::validation("目录中未找到游戏可执行文件"))?;
        (disc.install_root.clone(), disc.executable_rel.clone(), Some(disc))
    };

    let display_name = discovered
        .as_ref()
        .map(|d| d.display_name.clone())
        .unwrap_or_else(|| "Unknown Game".to_string());
    let platform_source = discovered
        .as_ref()
        .map(|d| d.platform_source)
        .unwrap_or(PlatformSource::Local);
    let platform_app_id = discovered.and_then(|d| d.platform_app_id);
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

    Ok(GameWorkbenchBundle {
        game,
        active_rule,
        pending_suggestions,
        branches,
        snapshots,
        workspace_diff,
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
    if let Some(sid) = suggestion_id {
        if rule_yaml.trim().is_empty() {
            return Ok(state.vault.accept_rule_suggestion(&sid)?);
        }
        let doc: SaveRuleDocument = serde_yaml::from_str(&rule_yaml)
            .map_err(|e| AppErrorPayload::validation(format!("规则 YAML 无效：{e}")))?;
        let rid = state.vault.set_active_rule(&game_id, doc)?;
        let _ = state.vault.dismiss_rule_suggestion(&sid);
        return Ok(rid);
    }
    let doc: SaveRuleDocument = serde_yaml::from_str(&rule_yaml)
        .map_err(|e| AppErrorPayload::validation(format!("规则 YAML 无效：{e}")))?;
    Ok(state.vault.set_active_rule(&game_id, doc)?)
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
            ..
        } => Ok(serde_json::json!({
            "kind": "started",
            "sessionId": session_id,
            "pid": pid,
            "preLaunchSnapshot": pre_launch_snapshot,
        })),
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
    let (storage, codec) = state.get_or_open_plain_remote(&remote_id)?;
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
        SyncExecutionOutcome::UpToDate => {}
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
    #[cfg(windows)]
    {
        let status = match gamesaver_session_runtime::DaemonPipeClient::connect_default(
            env!("CARGO_PKG_VERSION"),
        ) {
            Ok(client) => DaemonStatusView {
                status: "connected".to_string(),
                version: Some(client.daemon_version),
                rss_bytes: 0,
                io_providers_active: client.providers.file || client.providers.registry,
                verified_user_sid: Some(client.verified_user_sid),
            },
            Err(_) => DaemonStatusView {
                status: "service_missing".to_string(),
                ..DaemonStatusView::default()
            },
        };
        *state.daemon_status.lock().unwrap() = status.clone();
        emit_event(&app, EVENT_DAEMON_STATUS_CHANGED, status.clone());
        Ok(status)
    }
    #[cfg(not(windows))]
    {
        let status = DaemonStatusView::default();
        emit_event(&app, EVENT_DAEMON_STATUS_CHANGED, status.clone());
        Ok(status)
    }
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
