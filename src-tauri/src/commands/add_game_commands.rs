use crate::{
    app_state::AppState,
    domain::{
        is_safe_path_segment,
        path_utils::{normalize_path, strip_verbatim_prefix},
        AppStore, Game, TaskCategory, TaskStatus,
    },
    repositories::GameRepository,
    services::{AddGameService, GameLibraryService, TaskService},
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager, State};
use walkdir::WalkDir;

const MAX_INSPECT_ENTRIES: usize = 4_000;
const MAX_EXECUTABLE_CANDIDATES: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExecutableCandidate {
    pub path: String,
    pub relative_path: String,
    pub file_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddGameSourceInspection {
    pub source_path: String,
    pub suggested_display_name: String,
    pub selected_executable: Option<String>,
    pub candidates: Vec<ExecutableCandidate>,
}

#[tauri::command]
pub async fn inspect_add_game_source(path: String) -> Result<AddGameSourceInspection, String> {
    super::run_blocking(move || inspect_source_path(&path)).await
}

fn inspect_source_path(raw_path: &str) -> Result<AddGameSourceInspection, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("请选择或拖入游戏文件夹或启动程序".to_string());
    }
    let input = PathBuf::from(trimmed);
    if !input.exists() {
        return Err("选择的路径不存在或不可访问".to_string());
    }
    let canonical = strip_verbatim_prefix(
        &input
            .canonicalize()
            .map_err(|err| format!("解析路径失败：{err}"))?,
    );
    let (source_dir, explicit_exe) = if canonical.is_file() {
        let is_exe = canonical
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
        if !is_exe {
            return Err("请拖入游戏文件夹，或 Windows .exe 启动程序".to_string());
        }
        let parent = canonical
            .parent()
            .ok_or_else(|| "无法确定启动程序所在目录".to_string())?
            .to_path_buf();
        (parent, Some(canonical))
    } else if canonical.is_dir() {
        (canonical, None)
    } else {
        return Err("选择的路径不是有效的文件夹或启动程序".to_string());
    };

    let suggested_display_name = source_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string();
    let folder_compact = compact_alphanumeric(&suggested_display_name);

    let mut scored: Vec<(i32, usize, ExecutableCandidate)> = Vec::new();
    for entry in WalkDir::new(&source_dir)
        .follow_links(false)
        .max_depth(3)
        .into_iter()
        .filter_entry(|entry| entry.depth() == 0 || !is_ignored_scan_directory(entry.path()))
        .take(MAX_INSPECT_ENTRIES)
    {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            continue;
        }
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        if is_ignored_utility_executable(&file_name) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.len() == 0 {
            continue;
        }
        let Ok(relative) = path.strip_prefix(&source_dir) else {
            continue;
        };
        let relative_path = relative.to_string_lossy().replace('\\', "/");
        let score = score_executable_candidate(
            &file_name,
            &relative_path,
            entry.depth(),
            metadata.len(),
            &folder_compact,
        );
        scored.push((
            score,
            entry.depth(),
            ExecutableCandidate {
                path: path.to_string_lossy().into_owned(),
                relative_path,
                file_name,
            },
        ));
    }

    scored.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then(left.1.cmp(&right.1))
            .then(
                left.2
                    .relative_path
                    .to_ascii_lowercase()
                    .cmp(&right.2.relative_path.to_ascii_lowercase()),
            )
    });

    let mut candidates: Vec<ExecutableCandidate> = scored
        .into_iter()
        .take(MAX_EXECUTABLE_CANDIDATES)
        .map(|(_, _, candidate)| candidate)
        .collect();

    if let Some(explicit) = explicit_exe.as_ref() {
        let explicit_norm = normalize_path(explicit);
        candidates.retain(|item| normalize_path(Path::new(&item.path)) != explicit_norm);
        let relative_path = explicit
            .strip_prefix(&source_dir)
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| {
                explicit
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
        let file_name = explicit
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        candidates.insert(
            0,
            ExecutableCandidate {
                path: explicit.to_string_lossy().into_owned(),
                relative_path,
                file_name,
            },
        );
        candidates.truncate(MAX_EXECUTABLE_CANDIDATES);
    }

    let selected_executable = explicit_exe
        .map(|path| path.to_string_lossy().into_owned())
        .or_else(|| candidates.first().map(|item| item.path.clone()));

    Ok(AddGameSourceInspection {
        source_path: source_dir.to_string_lossy().into_owned(),
        suggested_display_name,
        selected_executable,
        candidates,
    })
}

fn compact_alphanumeric(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

fn is_ignored_scan_directory(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "redist"
            | "_commonredist"
            | "commonredist"
            | "__installer"
            | "installer"
            | "directx"
            | "vcredist"
            | "dotnet"
            | "prerequisites"
            | "extras"
            | "support"
            | "crashreportclient"
            | "mono"
            | "monobleedingedge"
            | "il2cpp_data"
            | "engine"
    )
}

fn is_ignored_utility_executable(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    if matches!(
        stem,
        "setup"
            | "setup_x64"
            | "setup_x86"
            | "install"
            | "installer"
            | "dxsetup"
            | "7z"
            | "7za"
            | "ffmpeg"
            | "ffprobe"
            | "elevate"
            | "notification_helper"
            | "updater"
            | "patcher"
            | "cefsubproc"
            | "zfbrows"
    ) {
        return true;
    }
    [
        "unins",
        "uninstall",
        "unitycrashhandler",
        "crashreport",
        "crashpad",
        "ue4prereq",
        "ueprereq",
        "vc_redist",
        "vcredist",
        "dotnetfx",
        "ndp",
        "redist",
    ]
    .iter()
    .any(|prefix| stem.starts_with(prefix))
}

fn score_executable_candidate(
    file_name: &str,
    relative_path: &str,
    depth: usize,
    size_bytes: u64,
    folder_compact: &str,
) -> i32 {
    let mut score = match depth {
        1 => 40,
        2 => 20,
        _ => 5,
    };
    let lower = file_name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    let stem_compact = compact_alphanumeric(stem);
    if !folder_compact.is_empty() && !stem_compact.is_empty() {
        if stem_compact == folder_compact {
            score += 50;
        } else if (folder_compact.chars().count() >= 4 && stem_compact.contains(folder_compact))
            || (stem_compact.chars().count() >= 4 && folder_compact.contains(&stem_compact))
        {
            score += 25;
        }
    }
    if stem.ends_with("-win64-shipping") || stem.ends_with("-win32-shipping") {
        score += 30;
    }
    let rel_lower = relative_path.to_ascii_lowercase();
    if rel_lower.contains("binaries/win64/") || rel_lower.contains("binaries/win32/") {
        score += 15;
    }
    if [
        "launcher",
        "config",
        "settings",
        "options",
        "editor",
        "server",
        "dedicated",
        "benchmark",
    ]
    .iter()
    .any(|hint| stem.contains(hint))
    {
        score -= 15;
    }
    if size_bytes >= 1024 * 1024 {
        score += 10;
    } else if size_bytes >= 100 * 1024 {
        score += 5;
    }
    score
}

struct ValidatedAddRequest {
    display_name: String,
    game_key: String,
    source: PathBuf,
    executable_relative_path: String,
}

fn validate_add_request(
    source_path: &str,
    executable_path: &str,
    display_name: &str,
    game_key: &str,
    games_root: &Path,
) -> Result<ValidatedAddRequest, String> {
    let source = PathBuf::from(source_path.trim());
    let executable = PathBuf::from(executable_path.trim());
    let display_name = display_name.trim().to_string();
    if display_name.is_empty() {
        return Err("游戏名称不能为空".to_string());
    }
    let game_key = Game::derive_game_key(game_key);
    // 用领域层的 `is_safe_path_segment` 而不是手写分隔符检查：手写那版漏了 `..` 与 `.`，
    // 而 game_key 会被拼进远程路径（云端存档目录、本体目录）并直接作用于远端文件。
    if !is_safe_path_segment(&game_key) {
        return Err("游戏标识不能为空，且不能包含路径分隔符".to_string());
    }
    let executable_relative_path = AddGameService::validate_source(&source, &executable)?;
    let source = source
        .canonicalize()
        .map_err(|err| format!("解析游戏目录失败：{err}"))?;
    if paths_overlap(&source, games_root) {
        return Err("原始游戏目录不能位于 GameSaver 受管游戏目录内，或包含该目录".to_string());
    }
    Ok(ValidatedAddRequest {
        display_name,
        game_key,
        source,
        executable_relative_path,
    })
}

fn check_store_conflicts(store: &AppStore, game_key: &str, managed_path: &Path) -> Result<(), String> {
    if store.games.iter().any(|game| game.game_key == game_key) {
        return Err("游戏标识已存在，请在游戏库继续设置，或删除现有记录后重试".to_string());
    }
    if store
        .games
        .iter()
        .any(|game| game.managed_path == managed_path.to_string_lossy())
    {
        return Err("受管游戏目录已存在".to_string());
    }
    Ok(())
}

#[tauri::command]
pub fn start_add_game_task(
    app: AppHandle,
    state: State<AppState>,
    source_path: String,
    executable_path: String,
    display_name: String,
    game_key: String,
    allow_large_source: bool,
) -> Result<String, String> {
    let games_root = state.games_root()?;
    let ValidatedAddRequest {
        display_name,
        game_key,
        source,
        executable_relative_path,
    } = validate_add_request(
        &source_path,
        &executable_path,
        &display_name,
        &game_key,
        &games_root,
    )?;

    let operation_key = state.claim_game_add(&game_key)?;
    let mut reservation = AddOperationGuard {
        state: &state,
        key: Some(operation_key.clone()),
    };

    let game_uid = uuid::Uuid::new_v4().to_string();
    let managed_path = games_root.join(&game_uid);
    {
        let store = state
            .store
            .lock()
            .map_err(|_| "lock GameSaver store failed".to_string())?;
        check_store_conflicts(&store, &game_key, &managed_path)?;
    }
    let task_id = TaskService::create(
        &state,
        "add_game",
        TaskCategory::Maintenance,
        Some(game_uid.clone()),
        "准备添加游戏",
    )?;
    let games_root = match (|| {
        let root = state.games_root()?;
        if paths_overlap(&source, &root) {
            return Err("原始游戏目录不能与当前受管游戏库重叠".to_string());
        }
        Ok(root)
    })() {
        Ok(root) => root,
        Err(error) => {
            TaskService::finish(
                &state,
                &task_id,
                TaskStatus::Failed,
                0,
                "读取当前游戏库位置失败",
                None,
                Some(error.clone()),
            );
            return Err(error);
        }
    };
    let app_handle = app.clone();
    let task_id_for_thread = task_id.clone();
    let games_root_for_cleanup = games_root.clone();
    let game_uid_for_cleanup = game_uid.clone();
    let spawn = std::thread::Builder::new()
        .name("add-game".into())
        .spawn(move || {
            let worker_state = app_handle.state::<AppState>();
            let _reservation = AddOperationGuard {
                state: &worker_state,
                key: Some(operation_key),
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || -> Result<(Game, String), String> {
                    TaskService::update(
                        &app_handle.state(),
                        &task_id_for_thread,
                        TaskStatus::Running,
                        1,
                        "正在检查游戏目录",
                        None,
                    );
                    let copy_result = AddGameService::copy_to_managed_with_commit(
                        &source,
                        &games_root,
                        &game_uid,
                        executable_relative_path,
                        allow_large_source,
                        |progress, message| {
                            TaskService::update(
                                &app_handle.state(),
                                &task_id_for_thread,
                                TaskStatus::Running,
                                progress,
                                message,
                                None,
                            )
                        },
                        || TaskService::is_cancelled(&app_handle.state(), &task_id_for_thread),
                        || TaskService::begin_commit(&app_handle.state(), &task_id_for_thread),
                    )?;
                    let mut game = Game::new_pending(
                        display_name,
                        copy_result.managed_path.to_string_lossy(),
                        copy_result.executable_relative_path,
                    );
                    game.game_uid = game_uid.clone();
                    game.game_key = game_key.clone();
                    game.mark_body_upload_pending();
                    let copied_message = format!(
                        "游戏已加入，复制 {} 个文件（{} MB），等待存档设置",
                        copy_result.file_count,
                        copy_result.total_bytes / 1024 / 1024
                    );
                    let state: State<AppState> = app_handle.state();
                    let mut store = state
                        .store
                        .lock()
                        .map_err(|_| "lock GameSaver store failed".to_string())?;
                    let mut candidate = store.clone();
                    GameLibraryService::register_pending(&mut candidate, game.clone())?;
                    GameRepository::persist(&app_handle, &candidate)?;
                    *store = candidate;
                    drop(store);
                    crate::events::library_changed(&state);
                    if let Err(error) = AddGameService::complete_copy(&games_root, &game_uid) {
                        crate::logging::error(format!(
                            "游戏已登记，添加事务将在启动时收尾：{error}"
                        ));
                    }
                    Ok((game, copied_message))
                },
            ))
            .unwrap_or_else(|_| Err("添加游戏线程异常中止，重启后将恢复现场".into()));
            if result.is_err() {
                let unregistered = worker_state
                    .store
                    .lock()
                    .map(|store| {
                        !store
                            .games
                            .iter()
                            .any(|game| game.game_uid == game_uid_for_cleanup)
                    })
                    .unwrap_or(false);
                if unregistered {
                    if let Err(cleanup_error) = AddGameService::cleanup_copy_artifacts(
                        &games_root_for_cleanup,
                        &game_uid_for_cleanup,
                    ) {
                        crate::logging::error(format!(
                            "添加游戏失败后的本体清理失败：{cleanup_error}"
                        ));
                    }
                }
            }
            match result {
                Ok((game, message)) => TaskService::finish(
                    &app_handle.state(),
                    &task_id_for_thread,
                    TaskStatus::Success,
                    100,
                    message,
                    serde_json::to_value(game).ok(),
                    None,
                ),
                Err(error) if error == "任务已取消" => TaskService::finish(
                    &app_handle.state(),
                    &task_id_for_thread,
                    TaskStatus::Cancelled,
                    100,
                    "已取消添加游戏",
                    None,
                    None,
                ),
                Err(error) => TaskService::finish(
                    &app_handle.state(),
                    &task_id_for_thread,
                    TaskStatus::Failed,
                    100,
                    "添加游戏失败",
                    None,
                    Some(error),
                ),
            }
        });
    if let Err(error) = spawn {
        TaskService::finish(
            &state,
            &task_id,
            TaskStatus::Failed,
            0,
            "启动添加游戏任务失败",
            None,
            Some(error.to_string()),
        );
        return Err(format!("启动添加游戏线程失败：{error}"));
    }
    reservation.key = None;
    Ok(task_id)
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    let left = normalize_path(left);
    let right = normalize_path(right);
    left == right || left.starts_with(&(right.clone() + "\\")) || right.starts_with(&(left + "\\"))
}

struct AddOperationGuard<'a> {
    state: &'a AppState,
    key: Option<String>,
}

impl Drop for AddOperationGuard<'_> {
    fn drop(&mut self) {
        if let Some(key) = self.key.as_deref() {
            self.state.release_operation(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        check_store_conflicts, inspect_source_path, paths_overlap, validate_add_request,
        AddOperationGuard,
    };
    use crate::{
        app_state::AppState,
        domain::{AppStore, Game},
    };
    use std::{collections::HashMap, fs, path::{Path, PathBuf}};

    #[test]
    fn paths_overlap_detects_identical_parent_and_child_only() {
        assert!(paths_overlap(Path::new(r"D:\Games"), Path::new(r"D:\Games")));
        assert!(paths_overlap(
            Path::new(r"D:\Games\Title"),
            Path::new(r"D:\Games")
        ));
        assert!(paths_overlap(
            Path::new(r"D:\Games"),
            Path::new(r"D:\Games\Managed")
        ));
        assert!(
            !paths_overlap(Path::new(r"D:\Games2"), Path::new(r"D:\Games")),
            "前缀相似的兄弟目录不得误判为重叠"
        );
        assert!(!paths_overlap(
            Path::new(r"D:\Other\Game"),
            Path::new(r"D:\Games")
        ));
    }

    #[test]
    fn validate_add_request_rejects_empty_name_unsafe_key_outside_exe_and_overlap() {
        let workspace = crate::test_support::TempWorkspace::new("add-cmd-validate");
        let source = workspace.join("source");
        let games_root = workspace.join("managed");
        let outside_exe = workspace.join("outside.exe");
        fs::create_dir_all(source.join("bin")).unwrap();
        fs::create_dir_all(&games_root).unwrap();
        let exe = source.join("bin").join("game.exe");
        fs::write(&exe, b"exe").unwrap();
        fs::write(&outside_exe, b"outside").unwrap();

        let source_str = source.to_string_lossy();
        let exe_str = exe.to_string_lossy();

        assert!(validate_add_request(&source_str, &exe_str, "   ", "valid", &games_root)
            .is_err_and(|err| err.contains("游戏名称不能为空")));

        for bad_key in ["", "  ", "..", ".", "foo/bar", r"foo\bar"] {
            assert!(
                validate_add_request(&source_str, &exe_str, "My Game", bad_key, &games_root)
                    .is_err(),
                "非法 game_key `{bad_key}` 必须被拒绝"
            );
        }

        assert!(validate_add_request(
            &source_str,
            &outside_exe.to_string_lossy(),
            "My Game",
            "my-game",
            &games_root
        )
        .is_err_and(|err| err.contains("必须位于游戏本体目录内")));

        // 源目录位于受管根目录内部
        let nested_source = games_root.join("nested");
        fs::create_dir_all(&nested_source).unwrap();
        let nested_exe = nested_source.join("game.exe");
        fs::write(&nested_exe, b"exe").unwrap();
        assert!(validate_add_request(
            &nested_source.to_string_lossy(),
            &nested_exe.to_string_lossy(),
            "Nested",
            "nested",
            &games_root
        )
        .is_err_and(|err| err.contains("受管游戏目录")));

        // 源目录包含受管根目录
        assert!(validate_add_request(
            &outside_exe.parent().unwrap().to_string_lossy(),
            &outside_exe.to_string_lossy(),
            "Parent",
            "parent",
            &games_root
        )
        .is_err_and(|err| err.contains("受管游戏目录")));
    }

    #[test]
    fn validate_add_request_normalizes_key_and_relative_executable_path() {
        let workspace = crate::test_support::TempWorkspace::new("add-cmd-ok");
        let source = workspace.join("MyGame");
        let games_root = workspace.join("ManagedGames");
        fs::create_dir_all(source.join("Binaries")).unwrap();
        fs::create_dir_all(&games_root).unwrap();
        let exe = source.join("Binaries").join("Launch.exe");
        fs::write(&exe, b"exe").unwrap();

        let validated = validate_add_request(
            &source.to_string_lossy(),
            &exe.to_string_lossy(),
            "  My   Game  ",
            "  My   Game  ",
            &games_root,
        )
        .expect("合法请求应通过校验");

        assert_eq!(validated.display_name, "My   Game");
        assert_eq!(validated.game_key, "my game");
        assert_eq!(validated.executable_relative_path, "Binaries/Launch.exe");
    }

    #[test]
    fn check_store_conflicts_rejects_duplicate_key_and_managed_path() {
        let mut game = Game::new_pending("Alpha", r"D:\Library\games\uid-1", "game.exe");
        game.game_key = "alpha".into();
        let store = AppStore {
            games: vec![game],
            ..AppStore::default()
        };

        assert!(
            check_store_conflicts(&store, "alpha", Path::new(r"D:\Library\games\uid-2"))
                .is_err_and(|err| err.contains("游戏标识已存在"))
        );
        assert!(
            check_store_conflicts(&store, "beta", Path::new(r"D:\Library\games\uid-1"))
                .is_err_and(|err| err.contains("受管游戏目录已存在"))
        );
        check_store_conflicts(&store, "beta", Path::new(r"D:\Library\games\uid-2"))
            .expect("无冲突记录应放行");
    }

    #[test]
    fn add_operation_guard_claims_exclusively_and_releases_on_drop() {
        let state = AppState::new(
            AppStore::default(),
            PathBuf::from("."),
            HashMap::new(),
            PathBuf::from("."),
        );
        {
            let key = state
                .claim_game_add("hollow-knight")
                .expect("首次添加占锁应成功");
            let _guard = AddOperationGuard {
                state: &state,
                key: Some(key),
            };
            assert!(
                state.claim_game_add("hollow-knight").is_err(),
                "同一 game_key 并发添加必须被互斥拒绝"
            );
            let other_key = state
                .claim_game_add("celeste")
                .expect("不同 game_key 可以独立占锁");
            state.release_operation(&other_key);
        }
        let reacquired = state
            .claim_game_add("hollow-knight")
            .expect("Guard 析构后应自动释放添加锁");
        state.release_operation(&reacquired);
    }

    #[test]
    fn inspect_source_filters_utilities_and_ranks_main_executable_first() {
        let workspace = crate::test_support::TempWorkspace::new("inspect-source-dir");
        let game_dir = workspace.join("Hollow Knight");
        fs::create_dir_all(game_dir.join("_CommonRedist")).unwrap();
        fs::create_dir_all(game_dir.join("Engine").join("Binaries")).unwrap();
        fs::write(game_dir.join("UnityCrashHandler64.exe"), vec![1u8; 4096]).unwrap();
        fs::write(game_dir.join("unins000.exe"), vec![1u8; 4096]).unwrap();
        fs::write(game_dir.join("ConfigTool.exe"), vec![1u8; 4096]).unwrap();
        fs::write(game_dir.join("hollow_knight.exe"), vec![1u8; 200_000]).unwrap();
        fs::write(
            game_dir.join("_CommonRedist").join("vc_redist.x64.exe"),
            vec![1u8; 4096],
        )
        .unwrap();
        fs::write(
            game_dir.join("Engine").join("Binaries").join("CrashReportClient.exe"),
            vec![1u8; 4096],
        )
        .unwrap();

        let inspected = inspect_source_path(&game_dir.to_string_lossy()).expect("目录扫描应成功");
        assert_eq!(inspected.suggested_display_name, "Hollow Knight");
        let names: Vec<&str> = inspected
            .candidates
            .iter()
            .map(|c| c.file_name.as_str())
            .collect();
        assert_eq!(names, vec!["hollow_knight.exe", "ConfigTool.exe"]);
        assert!(inspected
            .selected_executable
            .as_deref()
            .is_some_and(|p| p.ends_with("hollow_knight.exe")));
    }

    #[test]
    fn inspect_source_accepts_direct_exe_and_rejects_non_exe_files() {
        let workspace = crate::test_support::TempWorkspace::new("inspect-source-exe");
        let game_dir = workspace.join("Celeste");
        fs::create_dir_all(&game_dir).unwrap();
        let exe = game_dir.join("Celeste.exe");
        let alt = game_dir.join("Launcher.exe");
        let readme = game_dir.join("readme.txt");
        fs::write(&exe, vec![1u8; 200_000]).unwrap();
        fs::write(&alt, vec![1u8; 200_000]).unwrap();
        fs::write(&readme, b"hello").unwrap();

        // 直接传入 Launcher.exe 应锁定其所在目录并将 Launcher.exe 置顶选中
        let inspected = inspect_source_path(&alt.to_string_lossy()).expect("直接传 exe 应成功");
        assert_eq!(inspected.suggested_display_name, "Celeste");
        assert!(inspected
            .selected_executable
            .as_deref()
            .is_some_and(|p| p.ends_with("Launcher.exe")));
        assert_eq!(inspected.candidates[0].file_name, "Launcher.exe");
        assert_eq!(inspected.candidates.len(), 2);

        // 非 exe 文件被拒绝
        assert!(inspect_source_path(&readme.to_string_lossy())
            .is_err_and(|err| err.contains(".exe")));
    }
}
