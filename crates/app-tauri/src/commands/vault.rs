use crate::commands::dto::{
    BranchSyncSummary, GameWorkbenchBundle, SnapshotDetailView, SnapshotFileItemView,
    SnapshotRegistryItemView, VerifyAndGcResult,
};
use crate::commands::library::is_local_body_present;
use crate::error::AppErrorPayload;
use crate::events::{emit_event, EVENT_VAULT_WORKSPACE_CHANGED};
use crate::state::DesktopAppState;
use gamesaver_rule_engine::{
    FileScopePolicy, LudusaviCodec, RuleSource, SaveRuleDocument, ScopeRule, RULE_SCHEMA_VERSION,
};
use gamesaver_save_vault::{
    CommitSnapshotRequest, RestoreReport, RetentionPolicy, SnapshotDiff, SnapshotKind,
    SnapshotSummary,
};
use tauri::{AppHandle, State};

pub fn get_workbench_inner(
    state: &DesktopAppState,
    game_id: &str,
) -> Result<GameWorkbenchBundle, AppErrorPayload> {
    let game = state.vault.get_game(game_id)?;
    let local_body_present = is_local_body_present(&game);
    let installed_body_meta = if local_body_present {
        state.vault.get_installed_body_meta(game_id).ok().flatten()
    } else {
        None
    };
    let active_rule = state.vault.get_active_rule(game_id).ok();
    let pending_suggestions = state.vault.list_rule_suggestions(Some(game_id), true)?;
    let branches = state.vault.list_branches(game_id)?;
    let snapshots = state
        .vault
        .list_snapshots(game_id, Some(&game.active_branch), 100)?;
    // 本体已卸载或路径缺失时不计算工作区差异，避免将空 <gameRoot> 误判为「删除全部存档」
    let workspace_diff = if local_body_present && active_rule.is_some() {
        state.vault.inspect_workspace_diff(game_id).ok()
    } else {
        None
    };
    let active_branch_tip = branches
        .iter()
        .find(|b| b.branch_name == game.active_branch)
        .map(|b| b.tip_snapshot_id.as_str());
    let expected_sync_tip = active_branch_tip.or(game.head_snapshot_id.as_deref());
    let sync_refs = state
        .vault
        .list_sync_refs_for_game(game_id, &game.active_branch)?
        .into_iter()
        .map(|sr| {
            let in_sync_with_head = expected_sync_tip.is_some()
                && sr.remote_tip_id.as_deref() == expected_sync_tip;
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
    let mut device_names = state.vault.list_device_names();
    let local_dev = state.device_identity();
    if !local_dev.device_id.is_empty() && !local_dev.device_name.is_empty() {
        device_names.insert(local_dev.device_id, local_dev.device_name);
    }

    Ok(GameWorkbenchBundle {
        game,
        local_body_present,
        installed_body_meta,
        active_rule,
        pending_suggestions,
        branches,
        snapshots,
        workspace_diff,
        sync_refs,
        device_names,
    })
}

#[tauri::command]
pub fn vault_get_workbench(
    state: State<'_, DesktopAppState>,
    game_id: String,
) -> Result<GameWorkbenchBundle, AppErrorPayload> {
    get_workbench_inner(&state, &game_id)
}

pub fn commit_snapshot_inner(
    state: &DesktopAppState,
    game_id: &str,
    note: Option<String>,
    pin: bool,
    force: bool,
) -> Result<Option<SnapshotSummary>, AppErrorPayload> {
    let game = state.vault.get_game(game_id)?;
    if !is_local_body_present(&game) {
        return Err(AppErrorPayload::validation(
            "本地游戏本体未安装或安装目录不可访问，已阻止提交空快照以保护历史存档；请先重装本体或重绑安装目录",
        ));
    }
    let device_id = state.device_identity().device_id;
    let summary = state.vault.commit_snapshot(CommitSnapshotRequest {
        game_id: game_id.to_string(),
        kind: SnapshotKind::Manual,
        device_id,
        note,
        skip_if_unchanged: !force,
        pinned: pin,
    })?;
    Ok(summary)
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
    let summary = commit_snapshot_inner(
        &state,
        &game_id,
        note,
        pin.unwrap_or(false),
        force.unwrap_or(false),
    )?;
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

pub fn get_snapshot_detail_inner(
    state: &DesktopAppState,
    snapshot_id: &str,
) -> Result<SnapshotDetailView, AppErrorPayload> {
    let manifest = state.vault.get_snapshot_manifest(snapshot_id)?;
    let game = state.vault.get_game(&manifest.game_id).ok();
    let mut total_logical_bytes = 0u64;
    let files = manifest
        .files
        .into_iter()
        .map(|f| {
            total_logical_bytes = total_logical_bytes.saturating_add(f.size);
            let resolved_root = game.as_ref().and_then(|g| {
                state
                    .resolver
                    .resolve_file_template(
                        &f.scope_root_template,
                        &g.install_root,
                        g.steam_id_override.as_deref(),
                    )
                    .ok()
                    .map(|r| r.canonical_root.to_string_lossy().into_owned())
            });
            SnapshotFileItemView {
                scope_id: f.scope_id,
                scope_root_template: f.scope_root_template,
                resolved_root,
                rel_path: f.rel_path,
                size: f.size,
                mtime_unix: f.mtime_unix,
                content_hash: f.content_hash,
            }
        })
        .collect();
    let registries = manifest
        .registries
        .into_iter()
        .map(|r| SnapshotRegistryItemView {
            scope_id: r.scope_id,
            root_template: r.root_template,
            key_count: r.key_count,
            value_count: r.value_count,
            tree_hash: r.tree_hash,
        })
        .collect();

    Ok(SnapshotDetailView {
        snapshot_id: snapshot_id.to_string(),
        game_id: manifest.game_id,
        branch_name: manifest.branch_name,
        kind: manifest.kind,
        device_id: manifest.device_id,
        created_at: manifest.created_at,
        parent_id: manifest.parent_id,
        total_logical_bytes,
        files,
        registries,
    })
}

#[tauri::command]
pub fn vault_get_snapshot_detail(
    state: State<'_, DesktopAppState>,
    snapshot_id: String,
) -> Result<SnapshotDetailView, AppErrorPayload> {
    get_snapshot_detail_inner(&state, &snapshot_id)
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

pub fn ensure_game_not_running(
    state: &DesktopAppState,
    game_id: &str,
    action_label: &str,
) -> Result<(), AppErrorPayload> {
    let active = state
        .orchestrator
        .lock()
        .unwrap()
        .active_session_pids_for_game(game_id);
    if let Some((_sid, pids)) = active {
        let any_alive = pids
            .into_iter()
            .any(gamesaver_session_runtime::is_process_alive);
        if any_alive {
            return Err(AppErrorPayload::new(
                "GAME_RUNNING",
                format!("游戏当前正在运行中，请先退出游戏后再{action_label}，避免存档损坏或被覆盖"),
                true,
                None,
            ));
        }
        return Err(AppErrorPayload::new(
            "SESSION_FINALIZING",
            format!("游戏守护会话正在收尾中，请等待 2 秒或点击「结束守护」后再{action_label}"),
            true,
            None,
        ));
    }
    Ok(())
}

#[tauri::command]
pub fn vault_switch_branch(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    game_id: String,
    target_branch: String,
) -> Result<RestoreReport, AppErrorPayload> {
    ensure_game_not_running(&state, &game_id, "切换分支")?;
    let _game_lock = state.try_lock_game_op(&game_id, "切换分支")?;
    let game = state.vault.get_game(&game_id)?;
    if !is_local_body_present(&game) {
        return Err(AppErrorPayload::validation(
            "本地游戏本体未安装或安装目录不可访问，请先重装本体或重绑目录后再切换分支",
        ));
    }
    let device_id = state.device_identity().device_id;
    let report = state
        .vault
        .switch_branch_for_device(&game_id, &target_branch, &device_id)?;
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
    ensure_game_not_running(&state, &game_id, "恢复快照")?;
    let _game_lock = state.try_lock_game_op(&game_id, "恢复快照")?;
    let game = state.vault.get_game(&game_id)?;
    if !is_local_body_present(&game) {
        return Err(AppErrorPayload::validation(
            "本地游戏本体未安装或安装目录不可访问，请先重装本体或重绑目录后再恢复快照",
        ));
    }
    let device_id = state.device_identity().device_id;
    let report = state
        .vault
        .restore_snapshot_for_device(&game_id, &snapshot_id, &device_id)?;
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

fn deduplicate_scope_id(
    raw: &str,
    fallback: &str,
    seen: &mut std::collections::HashSet<String>,
) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c == ':' || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    let base = if cleaned.is_empty() || cleaned == "." || cleaned == ".." || cleaned.contains("..") {
        fallback.to_string()
    } else {
        cleaned
    };
    if seen.insert(base.to_ascii_lowercase()) {
        return base;
    }
    let mut suffix = 2usize;
    loop {
        let cand = format!("{base}-{suffix}");
        if seen.insert(cand.to_ascii_lowercase()) {
            return cand;
        }
        suffix += 1;
    }
}

/// 校验并保存用户手动编辑的存档规则：自动将绝对路径抽象为可移植路径变量（`<gameRoot>` / `<winAppData>` 等）
pub fn save_manual_rule_inner(
    state: &DesktopAppState,
    game_id: &str,
    raw_scopes: Vec<ScopeRule>,
) -> Result<SaveRuleDocument, AppErrorPayload> {
    if raw_scopes.is_empty() {
        return Err(AppErrorPayload::validation(
            "请至少配置一条存档目录或注册表保护范围",
        ));
    }

    let game = state.vault.get_game(game_id)?;
    let prev_rule = state.vault.get_active_rule(game_id).ok();
    let mut normalized_scopes = Vec::with_capacity(raw_scopes.len());
    let mut seen_scope_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut file_idx = 0usize;
    let mut reg_idx = 0usize;

    for scope in raw_scopes {
        match scope {
            ScopeRule::File(mut f) => {
                file_idx += 1;
                let trimmed = f.root.trim();
                if trimmed.is_empty() {
                    return Err(AppErrorPayload::validation("存档目录路径不能为空"));
                }
                if !trimmed.starts_with('<') {
                    let resolved = state
                        .resolver
                        .resolve_file_template(
                            trimmed,
                            &game.install_root,
                            game.steam_id_override.as_deref(),
                        )
                        .map_err(|e| AppErrorPayload::validation(format!("存档路径无效：{e}")))?;
                    let cand = state
                        .resolver
                        .canonicalize_to_template(&resolved.canonical_root, &game.install_root);
                    f.root = cand.template;
                } else {
                    f.root = trimmed.replace('\\', "/");
                }
                state
                    .resolver
                    .resolve_file_template(
                        &f.root,
                        &game.install_root,
                        game.steam_id_override.as_deref(),
                    )
                    .map_err(|e| AppErrorPayload::validation(format!("存档路径无效：{e}")))?;

                f.id = deduplicate_scope_id(&f.id, &format!("manual-file-{file_idx}"), &mut seen_scope_ids);
                f.include = f
                    .include
                    .into_iter()
                    .map(|s| s.trim().replace('\\', "/"))
                    .filter(|s| !s.is_empty())
                    .collect();
                f.exclude = f
                    .exclude
                    .into_iter()
                    .map(|s| s.trim().replace('\\', "/"))
                    .filter(|s| !s.is_empty())
                    .collect();
                if matches!(
                    f.policy,
                    FileScopePolicy::IncludeGlobs | FileScopePolicy::ExplicitFiles
                ) && f.include.is_empty()
                {
                    return Err(AppErrorPayload::validation(
                        "使用「通配符筛选」或「指定文件」策略时，请至少填写一条包含规则",
                    ));
                }
                normalized_scopes.push(ScopeRule::File(f));
            }
            ScopeRule::Registry(mut r) => {
                reg_idx += 1;
                let trimmed = r.root.trim().replace('/', "\\");
                if trimmed.is_empty() {
                    return Err(AppErrorPayload::validation("注册表路径不能为空"));
                }
                let lower = trimmed.to_ascii_lowercase();
                if lower.starts_with("hkey_current_user\\") {
                    r.root = format!("<hkcu>\\{}", &trimmed["hkey_current_user\\".len()..]);
                } else if lower.starts_with("hkcu\\") {
                    r.root = format!("<hkcu>\\{}", &trimmed["hkcu\\".len()..]);
                } else if lower.starts_with("<hkcu>\\") {
                    r.root = trimmed;
                } else {
                    r.root = format!("<hkcu>\\{}", trimmed.trim_start_matches('\\'));
                }
                state
                    .resolver
                    .resolve_registry_template(&r.root)
                    .map_err(|e| AppErrorPayload::validation(format!("注册表路径无效：{e}")))?;

                r.id = deduplicate_scope_id(&r.id, &format!("manual-reg-{reg_idx}"), &mut seen_scope_ids);
                r.include_values = r
                    .include_values
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                r.exclude_values = r
                    .exclude_values
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                r.exclude_subkeys = r
                    .exclude_subkeys
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                normalized_scopes.push(ScopeRule::Registry(r));
            }
        }
    }

    let doc = SaveRuleDocument {
        schema_version: RULE_SCHEMA_VERSION,
        game_id: game_id.to_string(),
        source: RuleSource::UserManual,
        confidence: 100,
        steam_id_format: prev_rule.and_then(|r| r.steam_id_format),
        scopes: normalized_scopes,
        notes: vec!["用户手动配置存档规则".to_string()],
    };

    state.vault.set_active_rule(game_id, doc.clone())?;
    state.sync_daemon_watchlist();
    Ok(doc)
}

#[tauri::command]
pub fn vault_save_manual_rule(
    state: State<'_, DesktopAppState>,
    game_id: String,
    scopes: Vec<ScopeRule>,
) -> Result<SaveRuleDocument, AppErrorPayload> {
    save_manual_rule_inner(&state, &game_id, scopes)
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
    state.sync_daemon_watchlist();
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
