use crate::services::process_service::TrackedProcessHandle;
use crate::{
    app_state::AppState,
    domain::{
        AppStore, Game, GameLifecycle, GameRuntime, GameRuntimeStatus, SaveProfile, SaveVersion,
        TaskCategory, TaskStatus, TaskSummary,
    },
    repositories::{GameRepository, SaveRepository},
    services::{GameBodyUpdateService, GameLibraryService, TaskService},
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    sync::Arc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Manager};

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchPrecheck {
    pub game_uid: String,
    pub can_launch: bool,
    pub body_directory_exists: bool,
    pub executable_exists: bool,
    pub save_profile_ready: bool,
    pub valid_scope_count: usize,
    pub issues: Vec<String>,
}

pub struct LaunchService;

impl LaunchService {
    pub fn precheck(
        store: &crate::domain::AppStore,
        game_uid: &str,
    ) -> Result<LaunchPrecheck, String> {
        let game =
            GameLibraryService::find(store, game_uid).ok_or_else(|| "游戏不存在".to_string())?;
        let mut issues = Vec::new();
        if !matches!(game.lifecycle, GameLifecycle::Active) {
            issues.push("游戏尚未完成设置".to_string());
        }
        let body_directory_exists = Path::new(&game.managed_path).is_dir();
        if !body_directory_exists {
            issues.push("游戏本体目录不存在".to_string());
        }
        let executable = match managed_executable_path(&game) {
            Ok(path) => path,
            Err(error) => {
                issues.push(error);
                PathBuf::new()
            }
        };
        let executable_exists = executable.is_file();
        if !executable_exists {
            issues.push("启动程序不存在".to_string());
        }
        let profile = store.save_profiles.iter().find(|profile| {
            profile.game_uid == game.game_uid
                && game.save_profile_id.as_deref() == Some(profile.profile_id.as_str())
                && profile.enabled
        });
        let save_profile_ready = profile.is_some();
        let valid_scope_count = profile
            .map(GameLibraryService::valid_scope_count)
            .unwrap_or_default();
        Ok(LaunchPrecheck {
            game_uid: game.game_uid,
            can_launch: issues.is_empty(),
            body_directory_exists,
            executable_exists,
            save_profile_ready,
            valid_scope_count,
            issues,
        })
    }

    pub fn launch(app: &AppHandle, state: &AppState, game_uid: String) -> Result<String, String> {
        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("解析应用数据目录失败：{err}"))?;
        let (game, profile, latest, task_id) = prepare_launch(&app_data_dir, state, game_uid)?;
        let app_handle = app.clone();
        let task_id_for_thread = task_id.clone();
        thread::spawn(move || {
            let state = app_handle.state::<AppState>();
            let result = run_game_session_in(
                &app_data_dir,
                state.inner(),
                &game,
                profile.as_ref(),
                latest.as_ref(),
                &task_id_for_thread,
            );
            conclude_session(&app_handle, &game.game_uid, &task_id_for_thread, result);
        });
        Ok(task_id)
    }

    pub fn launch_in(
        app_data_dir: PathBuf,
        state: Arc<AppState>,
        game_uid: String,
    ) -> Result<String, String> {
        Self::launch_in_with_auto_sync(app_data_dir, state, game_uid, |_, _| {})
    }

    pub fn launch_in_with_auto_sync(
        app_data_dir: PathBuf,
        state: Arc<AppState>,
        game_uid: String,
        on_auto_sync: impl FnOnce(String, String) + Send + 'static,
    ) -> Result<String, String> {
        let (game, profile, latest, task_id) = prepare_launch(&app_data_dir, &state, game_uid)?;
        let task_id_for_thread = task_id.clone();
        thread::spawn(move || {
            let result = run_game_session_in(
                &app_data_dir,
                &state,
                &game,
                profile.as_ref(),
                latest.as_ref(),
                &task_id_for_thread,
            );
            conclude_session_in(
                Some(&app_data_dir),
                &state,
                &game.game_uid,
                &task_id_for_thread,
                result,
                on_auto_sync,
            );
        });
        Ok(task_id)
    }

    /// 跨重启重建：把上次仍在运行、但运行时标记已随进程消亡的游戏会话接回来。
    ///
    /// 应用退出时承载会话的线程随之消失，但**游戏进程不会跟着死**。不重建的话，用户
    /// 重启后会看到「可启动」，再点一次就拉起第二个实例 —— 对存档型游戏，两个进程
    /// 同时写同一份存档；而且这场游玩结束时不会再有人提交存档版本，产品的核心承诺
    /// （「游戏退出后自动提交」）直接失效。
    ///
    /// 重建只做「接手」：不 spawn、不打断游戏，只把运行标记与任务记录恢复出来，然后
    /// 挂起一个等价于原会话的等待线程，等它自然退出后照常提交存档。
    ///
    /// 必须在事件推送器注入**之后**调用，否则重建产生的状态变化推不到前端。
    pub fn restore_running_sessions(app: &AppHandle, state: &AppState) -> Vec<String> {
        let mut restored = Vec::new();
        for (game, root) in adoptable_sessions(state) {
            match ensure_game_transactions_idle(app, state, &game.game_uid)
                .and_then(|()| resume_session(app, state, game, root))
            {
                Ok(game_uid) => restored.push(game_uid),
                Err(error) => crate::logging::error(format!("重建游戏会话失败：{error}")),
            }
        }
        if !restored.is_empty() {
            crate::logging::info(format!("已接回 {} 场上次未结束的游戏会话", restored.len()));
        }
        restored
    }
}

fn prepare_launch(
    app_data_dir: &Path,
    state: &AppState,
    game_uid: String,
) -> Result<(Game, Option<SaveProfile>, Option<SaveVersion>, String), String> {
    let game_uid = game_uid.trim().to_string();
    let operation_lock = state
        .save_operations
        .lock()
        .map_err(|_| "lock save operation state failed".to_string())?;
    // 同时看整游戏独占与云端同步两种 key：云端上传/还原会读写本地存档目录，
    // 与「启动游戏时提交存档」是同一份数据。原先只查无前缀的 key，于是云端
    // 操作进行中仍能启动游戏 —— 那正是两边互相踩的窗口。
    // 直接把持着的 guard 传进去（`&MutexGuard` 解引用成 `&HashSet`）：此刻已持有
    // `save_operations` 锁，方法内部不会再取一次锁。
    if state.has_exclusive_operation(&operation_lock, &game_uid) {
        return Err("游戏正在进行存档版本操作".to_string());
    }
    ensure_game_transactions_idle_in(app_data_dir, state, &game_uid)?;
    if let Ok(sessions) = state.learning_sessions.lock() {
        if sessions.values().any(|s| s.view.game_uid == game_uid) {
            return Err("游戏正在进行存档识别学习，无法直接启动".to_string());
        }
    }
    // 检查与写入在同一次加锁内完成（`begin_runtime` 内部保证），并且先于
    // 释放 operation_lock，避免同一游戏被并发拉起两个实例。
    state.begin_runtime(GameRuntime {
        game_uid: game_uid.clone(),
        status: GameRuntimeStatus::Launching,
        pid: None,
        started_at: Some(now_iso()),
        task_id: None,
    })?;
    drop(operation_lock);
    let loaded = (|| -> Result<(Game, Option<SaveProfile>, Option<SaveVersion>), String> {
        let store = state
            .store
            .lock()
            .map_err(|_| "lock GameSaver store failed".to_string())?;
        let check = LaunchService::precheck(&store, &game_uid)?;
        if !check.can_launch {
            return Err(format!("无法启动游戏：{}", check.issues.join("、")));
        }
        let game = GameLibraryService::find(&store, &game_uid)
            .ok_or_else(|| "游戏不存在".to_string())?;
        // 与跨重启接手共用同一套挑选规则，避免两条路径认的配置不是同一个。
        let (profile, latest) = session_inputs_from_store(&store, &game);
        Ok((game, profile, latest))
    })();
    let (game, profile, latest) = match loaded {
        Ok(value) => value,
        Err(error) => {
            state.remove_runtime(&game_uid);
            return Err(error);
        }
    };
    let task_id = match TaskService::create(
        state,
        "launch_game",
        TaskCategory::Session,
        Some(game_uid.clone()),
        "准备启动游戏",
    ) {
        Ok(task_id) => task_id,
        Err(error) => {
            state.remove_runtime(&game_uid);
            return Err(error);
        }
    };
    state.update_runtime(&game_uid, |runtime| {
        runtime.task_id = Some(task_id.clone());
    });
    Ok((game, profile, latest, task_id))
}

fn ensure_game_transactions_idle(
    app: &AppHandle,
    state: &AppState,
    game_uid: &str,
) -> Result<(), String> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("解析应用数据目录失败：{err}"))?;
    ensure_game_transactions_idle_in(&app_data_dir, state, game_uid)
}

fn ensure_game_transactions_idle_in(
    app_data_dir: &Path,
    state: &AppState,
    game_uid: &str,
) -> Result<(), String> {
    GameBodyUpdateService::ensure_no_pending_update(&state.games_root()?, game_uid)?;
    SaveRepository::ensure_no_pending_restore_in(app_data_dir, game_uid)
}

/// 会话的「根进程」：决定如何等待它退出、以及取消时如何终止它。
///
/// 区分两条来源，是因为跨重启接手的会话没有 `Child` 句柄 —— 进程在应用启动之前
/// 就已经跑起来了，我们只是半路认领，只能靠句柄探测存活、按 PID 终止。
enum SessionRoot {
    /// 本次会话由自己 spawn，持有完整句柄。
    Spawned(Child),
    /// 跨重启接手：进程早于本次应用启动就已存在。
    Adopted {
        pid: u32,
        /// 持有句柄有两个作用：让存活探测无需反复开句柄；在会话存续期间阻止
        /// Windows 回收该 PID，使后续按 PID 的终止不会打错目标。
        handle: TrackedProcessHandle,
    },
}

impl SessionRoot {
    fn pid(&self) -> u32 {
        match self {
            SessionRoot::Spawned(child) => child.id(),
            SessionRoot::Adopted { pid, .. } => *pid,
        }
    }

    /// 探测根进程是否已退出。
    fn probe(&mut self) -> Result<RootProbe, String> {
        match self {
            SessionRoot::Spawned(child) => child
                .try_wait()
                .map_err(|err| format!("等待游戏退出失败：{err}"))
                .map(|status| match status {
                    Some(status) => RootProbe::Exited(Some(status)),
                    None => RootProbe::Running,
                }),
            SessionRoot::Adopted { handle, .. } => Ok(if handle.is_alive() {
                RootProbe::Running
            } else {
                // 接手的会话拿不到退出码：进程不是我们的子进程，没有可回收的退出状态。
                RootProbe::Exited(None)
            }),
        }
    }

    /// 终止根进程。调用方负责在有界等待后处理仍未退出的子进程。
    fn terminate(&mut self) {
        match self {
            SessionRoot::Spawned(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            SessionRoot::Adopted { pid, .. } => {
                crate::services::process_service::terminate_process(*pid);
            }
        }
    }
}

/// 一次根进程探测的结果。
enum RootProbe {
    Running,
    /// 已退出。`None` 表示拿不到退出码（接手的会话）。
    Exited(Option<ExitStatus>),
}

/// 一场游戏会话的结束方式。
///
/// 必须在类型上把「游戏自己退出」和「用户主动取消」分开：两者的收尾完全不同 ——
/// 前者要提交存档快照，后者绝不能提交（游戏进程可能还在写盘）。此前这里统一返回
/// `ExitStatus`，上游无从分辨，取消也就被当成正常退出，照常快照并标记成功。
#[derive(Debug)]
enum GameSessionEnd {
    /// 根进程与所有被跟踪的子进程都已自然退出。
    ///
    /// 退出码是 `Option`：自己 spawn 的会话能拿到，跨重启接手的会话拿不到。
    Exited(Option<ExitStatus>),
    /// 用户请求取消，进程树已由 [`terminate_session`] 收尾。
    Cancelled,
}

/// [`run_game_session`] 的结果：要么产出了存档版本，要么整场会话被取消。
#[derive(Debug)]
enum GameSessionOutcome {
    Saved {
        message: String,
        summary: serde_json::Value,
    },
    Cancelled,
}

fn has_running_process_in_directory(managed_path: &Path) -> bool {
    if !managed_path.is_dir() {
        return false;
    }
    crate::services::process_service::find_processes_in_directory(managed_path)
        .into_iter()
        .any(|pid| {
            let Some(handle) = TrackedProcessHandle::open(pid) else {
                return false;
            };
            if !handle.is_alive() {
                return false;
            }
            if let Some(image_path) = crate::services::process_service::get_process_image_path(pid)
            {
                let file_name = image_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default();
                if crate::services::process_service::is_ignored_process_name(file_name) {
                    return false;
                }
            }
            true
        })
}

fn format_spawn_error(err: &std::io::Error) -> String {
    if err.raw_os_error() == Some(740) {
        "启动游戏失败：该游戏需要管理员权限运行，请以管理员身份重启 GameSaver 后重试".to_string()
    } else {
        format!("启动游戏失败：{err}")
    }
}

fn session_failure_message(error: &str) -> &'static str {
    if error.starts_with("启动游戏失败") {
        "启动游戏失败"
    } else {
        "游戏会话结束，但存档版本提交失败"
    }
}

fn run_game_session_in(
    app_data_dir: &Path,
    state: &AppState,
    game: &Game,
    profile: Option<&SaveProfile>,
    latest: Option<&SaveVersion>,
    task_id: &str,
) -> Result<GameSessionOutcome, String> {
    // spawn 之前先看一眼：任务若在「创建」与「spawn」之间被取消（或已被删除），
    // 就不要再拉起一个没人跟踪的游戏进程。
    if TaskService::is_cancelled(state, task_id) {
        return Ok(GameSessionOutcome::Cancelled);
    }
    if has_running_process_in_directory(Path::new(&game.managed_path)) {
        return Err("启动游戏失败：检测到该游戏已在运行，请先关闭当前游戏窗口".to_string());
    }
    let pre_launch_baseline = profile
        .and_then(|active_profile| {
            protect_dirty_save_before_launch_in(
                app_data_dir,
                state,
                game,
                active_profile,
                latest,
                task_id,
            )
        });
    let effective_latest = pre_launch_baseline.as_ref().or(latest);
    if TaskService::is_cancelled(state, task_id) {
        return Ok(GameSessionOutcome::Cancelled);
    }
    let executable = managed_executable_path(game)?;
    let working_directory = game
        .launch
        .working_directory_relative_path
        .as_deref()
        .map(|relative| safe_join(Path::new(&game.managed_path), relative))
        .transpose()?
        .unwrap_or_else(|| {
            executable
                .parent()
                .unwrap_or(Path::new(&game.managed_path))
                .to_path_buf()
        });
    let mut command = Command::new(&executable);
    command
        .args(&game.launch.arguments)
        .current_dir(&working_directory);
    let child = command
        .spawn()
        .map_err(|err| format_spawn_error(&err))?;
    let pid = child.id();
    state.set_runtime(GameRuntime {
        game_uid: game.game_uid.clone(),
        status: GameRuntimeStatus::Running,
        pid: Some(pid),
        started_at: Some(now_iso()),
        task_id: Some(task_id.to_string()),
    });
    let mut root = SessionRoot::Spawned(child);
    finish_game_session_in(
        app_data_dir,
        state,
        game,
        profile,
        effective_latest,
        task_id,
        &mut root,
    )
}

/// 启动游戏前若磁盘上存在尚未提交的本地存档改动（例如用户在软件外游玩或手动修改了存档），
/// 先自动落盘一份保护快照作为本场会话的新基线；若磁盘干净则快速返回 `None`，绝不阻塞启动。
fn protect_dirty_save_before_launch_in(
    app_data_dir: &Path,
    state: &AppState,
    game: &Game,
    profile: &SaveProfile,
    latest: Option<&SaveVersion>,
    task_id: &str,
) -> Option<SaveVersion> {
    let version = match SaveRepository::commit_in(state, game, profile, latest, |_, _| {}) {
        Ok(Some(version)) => version,
        Ok(None) => return None,
        Err(error) => {
            crate::logging::warn(format!(
                "启动前检测本地未提交存档失败（不阻断启动）：game_uid={} error={error}",
                game.game_uid
            ));
            return None;
        }
    };
    let pending = version.clone();
    let persist_result = state.with_store_mut(|candidate| {
        let Some(game_record) = candidate
            .games
            .iter_mut()
            .find(|item| item.game_uid == game.game_uid)
        else {
            return Err("游戏记录不存在".to_string());
        };
        candidate.save_versions.push(version.clone());
        game_record.latest_save_version_id = Some(version.version_id.clone());
        let keep_versions = game_record
            .save_profile_id
            .as_deref()
            .and_then(|pid| {
                candidate
                    .save_profiles
                    .iter()
                    .find(|p| p.game_uid == game.game_uid && p.profile_id == pid && p.enabled)
                    .map(|p| p.keep_versions)
            })
            .unwrap_or(profile.keep_versions);
        let pruned =
            SaveRepository::prune_game_save_versions(candidate, &game.game_uid, keep_versions);
        GameRepository::persist_in(app_data_dir, candidate)?;
        Ok(pruned)
    });
    match persist_result {
        Ok(pruned) => {
            if let Some(versions) = pruned.as_ref() {
                if let Err(error) = SaveRepository::collect_garbage_in(state, versions) {
                    crate::logging::warn(format!(
                        "启动前保护快照回收旧对象失败（不影响启动）：game_uid={} error={error}",
                        game.game_uid
                    ));
                }
            }
            crate::repositories::release_pending_objects(&pending);
            TaskService::update(
                state,
                task_id,
                TaskStatus::Running,
                8,
                "已为启动前未提交的本地存档创建保护快照",
                None,
            );
            crate::logging::info(format!(
                "启动前自动保护本地未提交存档：game_uid={} version_id={}",
                game.game_uid, version.version_id
            ));
            Some(version)
        }
        Err(error) => {
            crate::repositories::release_pending_objects(&pending);
            crate::logging::warn(format!(
                "启动前持久化保护快照失败（不阻断启动）：game_uid={} error={error}",
                game.game_uid
            ));
            None
        }
    }
}

/// 等会话结束，然后提交存档快照。
///
/// 「自己 spawn」与「跨重启接手」两条路径在这里合流：它们只在对根进程的等待方式上
/// 不同，而「游戏退出之后要做什么」完全一致。分开写会让收尾逻辑各自演化 —— 取消该
/// 不该提交存档这类判断，最怕的就是两处不一致。
fn finish_game_session(
    app: &AppHandle,
    game: &Game,
    profile: Option<&SaveProfile>,
    latest: Option<&SaveVersion>,
    task_id: &str,
    root: &mut SessionRoot,
) -> Result<GameSessionOutcome, String> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("解析应用数据目录失败：{err}"))?;
    let state = app.state::<AppState>();
    finish_game_session_in(&app_data_dir, state.inner(), game, profile, latest, task_id, root)
}

fn finish_game_session_in(
    app_data_dir: &Path,
    state: &AppState,
    game: &Game,
    profile: Option<&SaveProfile>,
    latest: Option<&SaveVersion>,
    task_id: &str,
    root: &mut SessionRoot,
) -> Result<GameSessionOutcome, String> {
    TaskService::update(
        state,
        task_id,
        TaskStatus::Running,
        10,
        running_session_message(profile.is_some()),
        None,
    );
    match wait_for_game_session(root, Path::new(&game.managed_path), state, task_id)? {
        // 退出码不参与业务判断，但非正常退出时它是最直接的线索。
        GameSessionEnd::Exited(Some(status)) => {
            if !status.success() {
                crate::logging::error(format!(
                    "游戏进程异常退出：task_id={task_id} status={status}"
                ));
            }
        }
        // 接手的会话没有退出码可看，只留一条线索说明这条记录是怎么来的。
        GameSessionEnd::Exited(None) => {
            crate::logging::info(format!("接手的游戏会话已结束：task_id={task_id}"));
        }
        // 取消：进程树已经收尾，此时再去快照存档，等于对着一堆刚刚还在写盘的文件
        // 拍照，而且会话一结束就没人再跟踪这个游戏了。整场会话直接作废。
        GameSessionEnd::Cancelled => return Ok(GameSessionOutcome::Cancelled),
    }
    state.update_runtime(&game.game_uid, |runtime| {
        runtime.status = GameRuntimeStatus::Saving;
    });
    // 游戏退出提交前重读最新 store 中的配置与基线，避免长时间游玩期间调整过保留数或范围后
    // 仍沿用启动那一刻的旧快照。
    let (latest_game, latest_profile, latest_version) =
        load_latest_session_context(state, &game.game_uid)
            .unwrap_or_else(|| (game.clone(), profile.cloned(), latest.cloned()));
    TaskService::update(
        state,
        task_id,
        TaskStatus::Running,
        70,
        if latest_profile.is_some() {
            "游戏已退出，正在提交存档版本"
        } else {
            "游戏已退出，正在更新游戏状态"
        },
        None,
    );
    let version = latest_profile
        .as_ref()
        .map(|active_profile| {
            retry_transient_commit(
                &POST_EXIT_COMMIT_RETRY_DELAYS,
                |attempt, total| {
                    TaskService::update(
                        state,
                        task_id,
                        TaskStatus::Running,
                        70,
                        &format!("存档文件暂被占用，正在重试提交 ({attempt}/{total})"),
                        None,
                    );
                },
                || {
                    SaveRepository::commit_in(
                        state,
                        &latest_game,
                        active_profile,
                        latest_version.as_ref(),
                        |progress, message| {
                            TaskService::update(
                                state,
                                task_id,
                                TaskStatus::Running,
                                70 + progress / 3,
                                message,
                                None,
                            );
                        },
                    )
                },
            )
        })
        .transpose()?
        .flatten();
    let pending_version = version.clone();
    // 剪枝只改内存；对象回收（GC）必须等持久化成功之后再做，因此把剪枝结果带出闭包。
    let (version_summary, pruned_versions) = match state.with_store_mut(|candidate| {
        let now = now_iso();
        if let Some(version) = version {
            let version_id = version.version_id.clone();
            let file_count = version.files.len();
            candidate.save_versions.push(version);

            let Some(game_record) = candidate
                .games
                .iter_mut()
                .find(|item| item.game_uid == game.game_uid)
            else {
                return Err("游戏记录不存在".to_string());
            };
            // 新提交的版本马上就代表当前磁盘内容。先更新基线再剪枝，避免保留策略把
            // 上一次恢复的旧版本误当成仍然需要保护的本地版本。
            game_record.latest_save_version_id = Some(version_id.clone());
            game_record.last_played_at = Some(now);
            let active_profile_id = game_record.save_profile_id.clone();

            let keep_versions = active_profile_id
                .as_deref()
                .and_then(|pid| {
                    candidate
                        .save_profiles
                        .iter()
                        .find(|p| p.game_uid == game.game_uid && p.profile_id == pid && p.enabled)
                        .map(|p| p.keep_versions)
                })
                .or_else(|| latest_profile.as_ref().map(|p| p.keep_versions))
                .unwrap_or(5);
            let pruned =
                SaveRepository::prune_game_save_versions(candidate, &game.game_uid, keep_versions);
            GameRepository::persist_in(app_data_dir, candidate)?;
            Ok((
                serde_json::json!({ "created": true, "versionId": version_id, "fileCount": file_count }),
                pruned,
            ))
        } else {
            if let Some(game_record) = candidate
                .games
                .iter_mut()
                .find(|item| item.game_uid == game.game_uid)
            {
                game_record.last_played_at = Some(now);
            }
            GameRepository::persist_in(app_data_dir, candidate)?;
            Ok((serde_json::json!({ "created": false, "fileCount": 0 }), None))
        }
    }) {
        Ok(result) => result,
        Err(error) => {
            if let Some(version) = pending_version.as_ref() {
                crate::repositories::release_pending_objects(version);
            }
            return Err(error);
        }
    };
    // 版本清单已经落盘，此刻回收旧对象才是安全的：即使这里失败，磁盘清单与现存对象仍然
    // 自洽（最多多留几个已无引用的对象文件）。若把回收放进上面的闭包、跑在持久化之前，
    // 一旦 `persist` 失败，磁盘清单就会列着对象已被删除的版本，那些版本将永远无法恢复。
    if let Some(versions) = pruned_versions.as_ref() {
        if let Err(error) = SaveRepository::collect_garbage_in(state, versions) {
            crate::logging::warn(format!(
                "游戏退出后回收旧存档对象失败（不影响新版本落盘）：game_uid={} error={error}",
                game.game_uid
            ));
        }
    }
    if let Some(version) = pending_version.as_ref() {
        crate::repositories::release_pending_objects(version);
    }
    let message = if version_summary
        .get("created")
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
    {
        "游戏已退出，存档版本已提交"
    } else if latest_profile.is_none() {
        "游戏已退出，未启用存档保护"
    } else {
        "游戏已退出，没有新的存档变化"
    };
    Ok(GameSessionOutcome::Saved {
        message: message.to_string(),
        summary: version_summary,
    })
}

const LAUNCHER_HANDOFF_SESSION_WINDOW: Duration = Duration::from_secs(180);
const LAUNCHER_HANDOFF_GRACE: Duration = Duration::from_secs(2);
const NORMAL_EXIT_SETTLE_GRACE: Duration = Duration::from_millis(500);
const POST_EXIT_COMMIT_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(400),
    Duration::from_millis(800),
    Duration::from_millis(1500),
];

fn is_transient_commit_lock_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("os error 32")
        || lower.contains("os error 33")
        || lower.contains("os error 5")
        || lower.contains("being used by another process")
        || lower.contains("sharing violation")
        || lower.contains("lock violation")
        || lower.contains("access is denied")
        || error.contains("另一个程序正在使用此文件")
        || error.contains("进程无法访问文件")
        || error.contains("拒绝访问")
}

fn retry_transient_commit<T>(
    delays: &[Duration],
    mut on_retry: impl FnMut(usize, usize),
    mut attempt_commit: impl FnMut() -> Result<T, String>,
) -> Result<T, String> {
    let total_retries = delays.len();
    for (index, delay) in delays.iter().enumerate() {
        match attempt_commit() {
            Ok(value) => return Ok(value),
            Err(error) if is_transient_commit_lock_error(&error) => {
                crate::logging::warn(format!(
                    "游戏退出后提交存档命中短暂文件占用，准备重试 ({}/{}): {error}",
                    index + 1,
                    total_retries
                ));
                on_retry(index + 1, total_retries);
                if !delay.is_zero() {
                    thread::sleep(*delay);
                }
            }
            Err(error) => return Err(error),
        }
    }
    attempt_commit()
}

fn exit_settle_grace(session_elapsed: Duration, saw_child_processes: bool) -> Duration {
    if !saw_child_processes && session_elapsed < LAUNCHER_HANDOFF_SESSION_WINDOW {
        LAUNCHER_HANDOFF_GRACE
    } else {
        NORMAL_EXIT_SETTLE_GRACE
    }
}

fn should_auto_sync_save(app_data_dir: Option<&Path>) -> bool {
    let Some(dir) = app_data_dir else {
        return false;
    };
    let auto_sync_enabled = crate::repositories::BaiduConfigRepository::load(dir)
        .ok()
        .flatten()
        .map(|config| config.auto_sync_save)
        .unwrap_or(true);
    if !auto_sync_enabled {
        return false;
    }
    crate::services::BaiduNetdiskClient::load_configured(dir).is_ok()
}

fn wait_for_game_session(
    root: &mut SessionRoot,
    managed_path: &Path,
    state: &AppState,
    task_id: &str,
) -> Result<GameSessionEnd, String> {
    let root_pid = root.pid();
    let mut tracked_pids = HashSet::from([root_pid]);
    let mut tracked_handles: HashMap<u32, TrackedProcessHandle> = HashMap::new();
    let mut root_exited = false;
    let mut root_status: Option<ExitStatus> = None;
    let session_started = Instant::now();
    let mut saw_child_processes = false;
    let mut empty_since: Option<Instant> = None;
    let mut last_scan = Instant::now();

    let refresh_processes =
        |pids: &mut HashSet<u32>, handles: &mut HashMap<u32, TrackedProcessHandle>| {
            let tree_result = crate::services::learning::extend_tracked_process_tree(pids);

            // 即使进程树快照失败，也继续扫描受管目录；这样异常收尾至少还能拿到
            // 游戏目录内的子进程，避免只终止根进程后留下无人跟踪的游戏。
            let dir_pids =
                crate::services::process_service::find_processes_in_directory(managed_path);
            pids.extend(dir_pids);

            for &pid in pids.iter() {
                if pid != root_pid && !handles.contains_key(&pid) {
                    if let Some(handle) = TrackedProcessHandle::open(pid) {
                        if handle.is_alive() {
                            if let Some(image_path) =
                                crate::services::process_service::get_process_image_path(pid)
                            {
                                let file_name = image_path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or_default();
                                if crate::services::process_service::is_ignored_process_name(
                                    file_name,
                                ) {
                                    continue;
                                }
                            }
                            handles.insert(pid, handle);
                        }
                    }
                }
            }

            tree_result.map_err(|error| format!("刷新游戏进程树失败：{error}"))
        };

    // Initial scan to catch immediate launcher sub-processes
    if let Err(error) = refresh_processes(&mut tracked_pids, &mut tracked_handles) {
        terminate_session(root, root_exited, &mut tracked_handles);
        return Err(error);
    }

    loop {
        if TaskService::is_cancelled(state, task_id) {
            // 注意这里不能因为「根进程已退出」就提前返回：根往往只是个启动器
            // （UAC 提权 / 分离式启动），游戏本体还跑在被跟踪的子进程里。取消
            // 的语义是整场会话作废，必须把整棵进程树都收掉。
            //
            // 取消可能发生在两次周期扫描（1s）之间，根进程此时可能刚刚派生出
            // 尚未登记的新子进程。因此在杀根前先补扫一次、杀根后再复扫一次
            // （Windows 上孤儿进程的 PPID 仍指向刚退出的根 PID），封死快速取消
            // 窗口里的子进程逃逸。
            let _ = refresh_processes(&mut tracked_pids, &mut tracked_handles);
            terminate_session_with_refresh(
                root,
                root_exited,
                &mut tracked_pids,
                &mut tracked_handles,
                &refresh_processes,
            );
            return Ok(GameSessionEnd::Cancelled);
        }

        // Check root process exit status
        if !root_exited {
            match root.probe() {
                Ok(RootProbe::Exited(status)) => {
                    root_exited = true;
                    root_status = status;
                    if let Err(error) = refresh_processes(&mut tracked_pids, &mut tracked_handles) {
                        terminate_session(root, root_exited, &mut tracked_handles);
                        return Err(error);
                    }
                }
                Ok(RootProbe::Running) => {}
                Err(error) => {
                    terminate_session(root, root_exited, &mut tracked_handles);
                    return Err(format!("等待游戏退出失败，已尝试终止游戏进程：{error}"));
                }
            }
        }

        // Periodic process tree and directory scan (every 1 second)
        if last_scan.elapsed() >= Duration::from_secs(1) {
            if let Err(error) = refresh_processes(&mut tracked_pids, &mut tracked_handles) {
                terminate_session(root, root_exited, &mut tracked_handles);
                return Err(error);
            }
            last_scan = Instant::now();
        }

        // Prune terminated child processes!
        // Because TrackedProcessHandle keeps an open handle, Windows cannot recycle the PID.
        // Once is_alive() returns false, the handle is dropped (closing it), and pruned.
        tracked_handles.retain(|_, handle| handle.is_alive());
        if !tracked_handles.is_empty() {
            saw_child_processes = true;
            empty_since = None;
        }

        // Exit evaluation:
        // When root process has exited and no non-ignored child/directory processes remain alive,
        // wait briefly so thin launchers can hand off to the real game executable and exiting games
        // finish flushing save handles before SaveRepository::commit runs.
        if root_exited && tracked_handles.is_empty() {
            let since = *empty_since.get_or_insert_with(Instant::now);
            let grace = exit_settle_grace(session_started.elapsed(), saw_child_processes);
            if since.elapsed() >= grace {
                if let Err(error) = refresh_processes(&mut tracked_pids, &mut tracked_handles) {
                    terminate_session(root, root_exited, &mut tracked_handles);
                    return Err(error);
                }
                tracked_handles.retain(|_, handle| handle.is_alive());
                if tracked_handles.is_empty() {
                    return Ok(GameSessionEnd::Exited(root_status));
                }
                saw_child_processes = true;
                empty_since = None;
            }
        }

        thread::sleep(Duration::from_millis(500));
    }
}

/// 取消会话时的收尾：把整棵被跟踪的进程树停掉，并确认它们真的退出了。
///
/// 顺序是先断根本、再清子进程 —— 先杀根可以立刻阻断它继续派生新进程，之后
/// 再把已经记录在案的子进程逐个终止，避免「边杀边生」。
///
/// 等待是有界的：终止失败（例如游戏以管理员权限启动、而本进程没有对应权限）
/// 时只记日志放弃，绝不把执行线程永久挂住。残留进程的跟踪标记会随会话结束一并
/// 清除，因此宁可留下一条错误日志，也不能让「运行中」状态卡死在界面上。
///
/// 跨重启接手来的会话也走同一条路：它的根不是我们的子进程，没有 `Child` 可用，
/// 由 [`SessionRoot::terminate`] 转为按 PID 终止。
fn terminate_session(
    root: &mut SessionRoot,
    root_exited: bool,
    tracked_handles: &mut HashMap<u32, TrackedProcessHandle>,
) {
    if !root_exited {
        root.terminate();
    }
    terminate_tracked_handles(tracked_handles);
}

fn terminate_session_with_refresh<F>(
    root: &mut SessionRoot,
    root_exited: bool,
    tracked_pids: &mut HashSet<u32>,
    tracked_handles: &mut HashMap<u32, TrackedProcessHandle>,
    refresh: &F,
) where
    F: Fn(&mut HashSet<u32>, &mut HashMap<u32, TrackedProcessHandle>) -> Result<(), String>,
{
    if !root_exited {
        root.terminate();
    }
    // 根进程刚刚终止，立刻补扫一次进程树，把「杀根瞬间刚派生出来」的子进程一并收网。
    let _ = refresh(tracked_pids, tracked_handles);
    terminate_tracked_handles(tracked_handles);
}

fn terminate_tracked_handles(tracked_handles: &mut HashMap<u32, TrackedProcessHandle>) {
    for (&pid, handle) in tracked_handles.iter() {
        if handle.is_alive() {
            crate::services::process_service::terminate_process(pid);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        tracked_handles.retain(|_, handle| handle.is_alive());
        if tracked_handles.is_empty() || Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    if !tracked_handles.is_empty() {
        let mut survivors: Vec<u32> = tracked_handles.keys().copied().collect();
        survivors.sort_unstable();
        crate::logging::error(format!(
            "取消游戏会话后仍有子进程未能终止，可能需要手动结束：pids={survivors:?}"
        ));
    }
}

/// 会话收尾：摘掉运行标记、按终态写任务记录、必要时触发自动同步。
///
/// 启动（自己 spawn）与重建（接手别人的进程）两条路径的收尾完全一致，收在这里避免
/// 两处各自演化 —— 「取消不触发云同步」这类约束最怕的就是只有一边守住了。
fn conclude_session(
    app: &AppHandle,
    game_uid: &str,
    task_id: &str,
    result: Result<GameSessionOutcome, String>,
) {
    let state = app.state::<AppState>();
    let app_data_dir = app.path().app_data_dir().ok();
    let app_for_sync = app.clone();
    conclude_session_in(
        app_data_dir.as_deref(),
        state.inner(),
        game_uid,
        task_id,
        result,
        move |uid, version_id| {
            crate::commands::cloud_save_commands::start_auto_upload_save_version_task(
                app_for_sync,
                uid,
                version_id,
            );
        },
    );
}

fn conclude_session_in(
    app_data_dir: Option<&Path>,
    state: &AppState,
    game_uid: &str,
    task_id: &str,
    result: Result<GameSessionOutcome, String>,
    on_auto_sync: impl FnOnce(String, String),
) {
    // 会话结束（无论成功或失败）先摘掉运行时标记，前端据此把「运行中」变回
    // 「启动游戏」；这一步会推送 runtime-changed。
    state.remove_runtime(game_uid);
    match result {
        Ok(GameSessionOutcome::Saved { message, summary }) => {
            TaskService::finish(
                state,
                task_id,
                TaskStatus::Success,
                100,
                message,
                Some(summary.clone()),
                None,
            );
            if summary
                .get("created")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                if let Some(version_id) = summary.get("versionId").and_then(|v| v.as_str()) {
                    if should_auto_sync_save(app_data_dir) {
                        on_auto_sync(game_uid.to_string(), version_id.to_string());
                    }
                }
            }
        }
        // 取消既不是成功也不是失败：用户在传输中心按下的就是「别继续了」，
        // 如实标记即可，也绝不能顺带触发一次云同步。
        Ok(GameSessionOutcome::Cancelled) => TaskService::finish(
            state,
            task_id,
            TaskStatus::Cancelled,
            100,
            "已取消启动游戏",
            None,
            None,
        ),
        Err(error) => TaskService::finish(
            state,
            task_id,
            TaskStatus::Failed,
            100,
            session_failure_message(&error),
            None,
            Some(error),
        ),
    }
}

/// 会话运行期间的任务文案。两条路径共用，避免同一种状态出现两种说法。
fn running_session_message(profile_ready: bool) -> &'static str {
    if profile_ready {
        "游戏正在运行，退出后将提交存档版本"
    } else {
        "游戏正在运行，未启用存档保护"
    }
}

/// 找出所有「进程仍在运行、但运行时标记已随上次退出丢失」的游戏。
///
/// 只做发现，不改变任何状态；是否接手由调用方决定。刻意不依赖 `AppHandle` —— 这条
/// 最容易出错的判断（「这个游戏到底还在不在跑」）因此可以在单元测试里直接验证。
fn adoptable_sessions(state: &AppState) -> Vec<(Game, SessionRoot)> {
    let games = match state.store.lock() {
        Ok(store) => store.games.clone(),
        Err(_) => return Vec::new(),
    };
    let mut found = Vec::new();
    for game in games {
        // 只有正常状态的游戏才可能在运行；迁移 / 移除中的游戏由各自的流程负责。
        if !matches!(game.lifecycle, GameLifecycle::Active) {
            continue;
        }
        // 本次启动已经标记过运行中的，不重复接手。
        if state.runtime_of(&game.game_uid).is_some() {
            continue;
        }
        if let Some(root) = adoptable_root(&game) {
            found.push((game, root));
        }
    }
    found
}

/// 在游戏目录里找一个可以接手的进程作为会话锚点。
///
/// 命中多个是常态（启动器 + 本体，或本体带起的子进程）。挑哪个当「根」不影响正确性：
/// 会话是否结束由 [`wait_for_game_session`] 对**整个目录**的进程跟踪决定，根只是一个
/// 存活锚点，以及取消时的首要目标。
fn adoptable_root(game: &Game) -> Option<SessionRoot> {
    let managed_path = Path::new(&game.managed_path);
    if !managed_path.is_dir() {
        return None;
    }
    crate::services::process_service::find_processes_in_directory(managed_path)
        .into_iter()
        .find_map(|pid| {
            let handle = TrackedProcessHandle::open(pid)?;
            // 从扫描到打开句柄之间进程可能已经退出。持有句柄同时保证 PID 在会话存续
            // 期间不被回收，使后续按 PID 的存活探测与终止都不会打错目标。
            handle
                .is_alive()
                .then_some(SessionRoot::Adopted { pid, handle })
        })
}

/// 接手一场跨重启仍在进行的会话：恢复运行标记与任务记录，然后挂起等待线程。
fn resume_session(
    app: &AppHandle,
    state: &AppState,
    game: Game,
    mut root: SessionRoot,
) -> Result<String, String> {
    let (profile, latest) = load_session_inputs(state, &game)?;
    let pid = root.pid();
    let previous = find_interrupted_session_task(state, &game.game_uid);
    // 原会话的起点就是那条任务的创建时间，比「接手时刻」更接近事实。
    let started_at = previous
        .as_ref()
        .and_then(|task| millis_to_seconds(&task.created_at))
        .unwrap_or_else(now_iso);
    let message = running_session_message(profile.is_some());
    let task_id = match previous {
        Some(task) => {
            // 复活上次那条记录，而不是新建一条：玩家看到的应当是一条连续的会话记录
            // （从「异常中断」回到「运行中」），而不是「一条中断 + 一条新的」。
            // `update` 不落盘，磁盘上仍是 Interrupted —— 若应用再次异常退出，下次启动
            // 会再走到这里，语义自洽。
            TaskService::update(state, &task.task_id, TaskStatus::Running, 10, message, None);
            task.task_id
        }
        None => TaskService::create(
            state,
            "launch_game",
            TaskCategory::Session,
            Some(game.game_uid.clone()),
            message,
        )?,
    };
    state.set_runtime(GameRuntime {
        game_uid: game.game_uid.clone(),
        status: GameRuntimeStatus::Running,
        pid: Some(pid),
        started_at: Some(started_at),
        task_id: Some(task_id.clone()),
    });
    crate::logging::info(format!(
        "接回上次未结束的游戏会话：game_uid={} pid={pid} task_id={task_id}",
        game.game_uid
    ));
    let app_handle = app.clone();
    let game_uid = game.game_uid.clone();
    let thread_game_uid = game_uid.clone();
    let thread_task_id = task_id.clone();
    thread::spawn(move || {
        let result = finish_game_session(
            &app_handle,
            &game,
            profile.as_ref(),
            latest.as_ref(),
            &thread_task_id,
            &mut root,
        );
        conclude_session(&app_handle, &thread_game_uid, &thread_task_id, result);
    });
    Ok(game_uid)
}

/// 找回该游戏上次因应用退出而中断的会话任务。
///
/// 取最近的一条：同一游戏可能留下多条历史中断记录（每次异常退出各一条），只有最新的
/// 那条对应「刚刚仍在进行的那场会话」。`TaskService::list` 已按创建时间降序，取首个命中。
///
/// 只需要 `task_id` 与 `created_at`，所以用列表视图 [`TaskSummary`] 即可 —— 会话任务的
/// `result` 可能很大，没必要为了找一个 id 把它搬出来。
fn find_interrupted_session_task(state: &AppState, game_uid: &str) -> Option<TaskSummary> {
    TaskService::list(state).ok()?.into_iter().find(|task| {
        task.task_type == "launch_game"
            && task.game_uid.as_deref() == Some(game_uid)
            && matches!(task.status, TaskStatus::Interrupted)
    })
}

/// 读取提交存档所需的输入（当前生效的存档配置与最近一版存档）。
///
/// 跨重启后必须重新读：`SaveProfile` 可能已被用户改动，`latest` 决定本次快照与哪一版
/// 做差异比较 —— 沿用上次启动时的内存副本，会让快照基于错误的基准。
fn load_session_inputs(
    state: &AppState,
    game: &Game,
) -> Result<(Option<SaveProfile>, Option<SaveVersion>), String> {
    let store = state
        .store
        .lock()
        .map_err(|_| "lock GameSaver store failed".to_string())?;
    Ok(session_inputs_from_store(&store, game))
}

fn load_latest_session_context(
    state: &AppState,
    game_uid: &str,
) -> Option<(Game, Option<SaveProfile>, Option<SaveVersion>)> {
    let store = state.store.lock().ok()?;
    let current = GameLibraryService::find(&store, game_uid)?;
    let (profile, latest) = session_inputs_from_store(&store, &current);
    Some((current, profile, latest))
}

/// 从 store 里挑出该游戏当前生效的存档配置与最近一版存档。
///
/// 抽成纯函数是为了让「启动」与「接手」共用同一套挑选规则 —— 两边各写一遍，迟早会出现
/// 启动时认的配置和接手时认的配置不是同一个。
fn session_inputs_from_store(
    store: &AppStore,
    game: &Game,
) -> (Option<SaveProfile>, Option<SaveVersion>) {
    let profile = store
        .save_profiles
        .iter()
        .find(|profile| {
            profile.game_uid == game.game_uid
                && game.save_profile_id.as_deref() == Some(profile.profile_id.as_str())
                && profile.enabled
        })
        .cloned();
    let latest = game
        .latest_save_version_id
        .as_ref()
        .and_then(|id| {
            store
                .save_versions
                .iter()
                .find(|version| &version.version_id == id)
        })
        .cloned();
    (profile, latest)
}

/// 任务记录用毫秒时间戳，而 `GameRuntime.started_at` 沿用秒级口径；
/// 接回会话时以原任务的创建时间作为会话起点，两者需要换算。
fn millis_to_seconds(millis: &str) -> Option<String> {
    millis
        .parse::<u64>()
        .ok()
        .map(|value| (value / 1000).to_string())
}

fn managed_executable_path(game: &Game) -> Result<PathBuf, String> {
    safe_join(
        Path::new(&game.managed_path),
        &game.launch.executable_relative_path,
    )
}

fn safe_join(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let relative = Path::new(relative);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err("启动路径包含无效的上级目录".to_string());
    }
    Ok(root.join(relative))
}

fn now_iso() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::game::{CloudStatus, LaunchConfig};
    use crate::domain::{AppStore, GameHealth};
    use crate::test_support::TempWorkspace;
    use std::sync::Arc;

    fn test_state(dir: &TempWorkspace) -> AppState {
        AppState::new(
            AppStore::default(),
            dir.to_path_buf(),
            HashMap::new(),
            dir.join("tasks.json"),
        )
    }

    /// 建一棵带 `Drop` 清理的测试目录树，理由见 `crate::test_support::TempWorkspace`。
    ///
    /// 此前这里只 `create_dir_all`、从不清理：`%TEMP%` 下实测积了 **547** 个
    /// `gamesaver-launch-*`。清理改挂 `Drop` 之后，正常结束与失败路径都能走。
    fn temp_root() -> TempWorkspace {
        TempWorkspace::new("launch")
    }

    /// 从 `root_pid` 出发展开进程树，返回第一个后代进程的 PID。
    ///
    /// 进程树的展开依赖系统快照里的父子关系，子进程并不是 spawn 完就立刻可见，
    /// 因此这里要轮询等待。
    fn wait_for_descendant(root_pid: u32) -> Option<u32> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let mut tracked = HashSet::from([root_pid]);
            let _ = crate::services::learning::extend_tracked_process_tree(&mut tracked);
            tracked.remove(&root_pid);
            if let Some(pid) = tracked.into_iter().next() {
                return Some(pid);
            }
            thread::sleep(Duration::from_millis(50));
        }
        None
    }

    /// S4 回归：取消一场会话必须停掉**整棵**被跟踪的进程树，而不是只杀根进程。
    ///
    /// 场景刻意模拟分离式启动器：根进程只是个转发层，真正的「游戏」是它的子进程。
    /// 修复前只 `child.kill()`，子进程会继续活着 —— 而 runtime 标记已经被摘掉，
    /// 于是游戏在无人跟踪的状态下继续写存档，快照出来的就是半截数据。
    #[test]
    #[cfg(target_os = "windows")]
    fn cancelling_a_session_terminates_the_tracked_process_tree() {
        let dir = temp_root();
        let state = Arc::new(test_state(&dir));
        let task_id = TaskService::create(
            &state,
            "launch_game",
            TaskCategory::Session,
            Some("game-1".to_string()),
            "准备启动游戏",
        )
        .expect("create task");

        // cmd 只负责派生，真正的「游戏」是它拉起的 ping（跑满 30 秒，足够取消）。
        let child = Command::new("cmd")
            .args(["/C", "ping", "-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn root process");
        let root_pid = child.id();
        let child_pid = wait_for_descendant(root_pid).expect("根进程应派生出子进程");
        assert!(crate::services::process_service::is_process_running(
            child_pid
        ));

        let wait_state = Arc::clone(&state);
        let wait_task_id = task_id.clone();
        let wait_dir = dir.to_path_buf();
        let session = thread::spawn(move || {
            let mut root = SessionRoot::Spawned(child);
            wait_for_game_session(&mut root, &wait_dir, &wait_state, &wait_task_id)
        });

        // 留出至少一轮扫描，确保子进程已经进了跟踪集合。
        thread::sleep(Duration::from_millis(2000));
        TaskService::cancel(&state, &task_id).expect("cancel task");

        let end = session
            .join()
            .expect("wait thread should not panic")
            .expect("wait should succeed");
        assert!(
            matches!(&end, GameSessionEnd::Cancelled),
            "取消后应报告 Cancelled，实际：{end:?}"
        );
        assert!(
            !crate::services::process_service::is_process_running(child_pid),
            "取消后子进程不应仍然存活（pid={child_pid}）"
        );
    }

    /// 修复不能把正常路径弄坏：游戏自己退出时仍应报告 Exited，且任务保持未取消。
    #[test]
    #[cfg(target_os = "windows")]
    fn a_session_that_ends_on_its_own_reports_exited() {
        let dir = temp_root();
        let state = test_state(&dir);
        let task_id = TaskService::create(
            &state,
            "launch_game",
            TaskCategory::Session,
            Some("game-1".to_string()),
            "准备启动游戏",
        )
        .expect("create task");

        let child = Command::new("ping")
            .args(["-n", "1", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn short lived process");

        let mut root = SessionRoot::Spawned(child);
        let end = wait_for_game_session(&mut root, &dir, &state, &task_id).expect("wait succeeds");
        assert!(
            matches!(&end, GameSessionEnd::Exited(_)),
            "自然结束应报告 Exited，实际：{end:?}"
        );
        assert!(!TaskService::is_cancelled(&state, &task_id));
    }

    /// 重建的发现逻辑：进程还在、运行时标记丢了，就应当被认出来并接手。
    ///
    /// 刻意把可执行文件复制进「游戏目录」再运行 —— 发现靠的是进程映像路径落在
    /// `managed_path` 之下，只有这样构造才真的走得到那条路径。
    #[test]
    #[cfg(target_os = "windows")]
    fn restore_finds_a_game_whose_process_outlived_the_app() {
        let dir = temp_root();
        let system_ping = Path::new("C:/Windows/System32/ping.exe");
        if !system_ping.is_file() {
            return;
        }
        let game_dir = dir.join("game");
        std::fs::create_dir_all(&game_dir).expect("create game dir");
        let executable = game_dir.join("ping.exe");
        std::fs::copy(system_ping, &executable).expect("copy ping into game dir");

        let mut child = Command::new(&executable)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn game process");
        let pid = child.id();

        let state = test_state(&dir);
        {
            let mut store = state.store.lock().expect("lock store");
            store.games.push(Game {
                game_uid: "game-1".to_string(),
                game_key: "game-1".to_string(),
                display_name: "样例游戏".to_string(),
                managed_path: game_dir.to_string_lossy().to_string(),
                lifecycle: GameLifecycle::Active,
                health: GameHealth::default(),
                cloud_status: CloudStatus::default(),
                launch: LaunchConfig::default(),
                cover: None,
                save_profile_id: None,
                save_protection_skipped: false,
                last_played_at: None,
                latest_save_version_id: None,
                added_at: None,
                pending_body_upload: None,
            });
        }

        let found = adoptable_sessions(&state);
        assert!(
            found.iter().any(|(game, _)| game.game_uid == "game-1"),
            "进程仍在游戏目录里运行，应当被发现"
        );
        assert_eq!(found.len(), 1, "只应命中这一个游戏");
        drop(found);

        let _ = child.kill();
        let _ = child.wait();
        assert!(
            !crate::services::process_service::is_process_running(pid),
            "测试收尾应终止游戏进程（pid={pid}）"
        );
    }

    /// 接手的会话在游戏自然退出后应报告 `Exited`，且**没有退出码** ——
    /// 进程不是我们的子进程，没有可回收的退出状态。
    #[test]
    #[cfg(target_os = "windows")]
    fn an_adopted_session_reports_exited_without_an_exit_code() {
        let dir = temp_root();
        let state = test_state(&dir);
        let task_id = TaskService::create(
            &state,
            "launch_game",
            TaskCategory::Session,
            Some("game-1".to_string()),
            "准备启动游戏",
        )
        .expect("create task");

        let mut child = Command::new("ping")
            .args(["-n", "2", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn short lived process");
        let pid = child.id();
        let handle = TrackedProcessHandle::open(pid).expect("hold handle");
        let mut root = SessionRoot::Adopted { pid, handle };

        let end = wait_for_game_session(&mut root, &dir, &state, &task_id).expect("wait succeeds");
        assert!(
            matches!(&end, GameSessionEnd::Exited(None)),
            "接手的会话自然结束应报告 Exited(None)，实际：{end:?}"
        );
        let _ = child.kill();
        let _ = child.wait();
    }

    /// 取消一场接手的会话，必须能终止那个**不是我们子进程**的游戏。
    #[test]
    #[cfg(target_os = "windows")]
    fn cancelling_an_adopted_session_terminates_the_process() {
        let dir = temp_root();
        let state = Arc::new(test_state(&dir));
        let task_id = TaskService::create(
            &state,
            "launch_game",
            TaskCategory::Session,
            Some("game-1".to_string()),
            "准备启动游戏",
        )
        .expect("create task");

        let mut child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn long lived process");
        let pid = child.id();
        let handle = TrackedProcessHandle::open(pid).expect("hold handle");
        let mut root = SessionRoot::Adopted { pid, handle };

        let wait_state = Arc::clone(&state);
        let wait_task_id = task_id.clone();
        let wait_dir = dir.to_path_buf();
        let session = thread::spawn(move || {
            wait_for_game_session(&mut root, &wait_dir, &wait_state, &wait_task_id)
        });

        thread::sleep(Duration::from_millis(1000));
        TaskService::cancel(&state, &task_id).expect("cancel task");

        let end = session
            .join()
            .expect("wait thread should not panic")
            .expect("wait should succeed");
        assert!(
            matches!(&end, GameSessionEnd::Cancelled),
            "取消后应报告 Cancelled，实际：{end:?}"
        );
        assert!(
            !crate::services::process_service::is_process_running(pid),
            "取消后接手的游戏进程不应仍然存活（pid={pid}）"
        );
        // 进程已被取消流程终止，这里只是回收它的退出状态。
        let _ = child.wait();
    }

    #[test]
    fn auto_sync_save_skips_when_unconfigured_or_disabled() {
        let dir = temp_root();
        // 空目录（未配置/未授权百度网盘）：必须跳过，不能创建注定失败的上传任务
        assert!(!super::should_auto_sync_save(Some(&dir)));
        assert!(!super::should_auto_sync_save(None));

        // 即使写入配置但无授权令牌，仍应跳过
        let cfg = crate::repositories::BaiduConfig {
            app_key: "key".into(),
            secret_key: "secret".into(),
            auto_upload_body: false,
            auto_sync_save: true,
            check_cloud_save_on_launch: true,
            cloud_save_keep_limit: 10,
        };
        crate::repositories::BaiduConfigRepository::save(&dir, cfg).unwrap();
        assert!(!super::should_auto_sync_save(Some(&dir)));
    }

    #[test]
    fn exit_settle_grace_gives_launcher_handoff_window_for_childless_config_launchers() {
        assert_eq!(
            super::exit_settle_grace(Duration::from_secs(3), false),
            super::LAUNCHER_HANDOFF_GRACE
        );
        assert_eq!(
            super::exit_settle_grace(Duration::from_secs(60), false),
            super::LAUNCHER_HANDOFF_GRACE
        );
        assert_eq!(
            super::exit_settle_grace(Duration::from_secs(3), true),
            super::NORMAL_EXIT_SETTLE_GRACE
        );
        assert_eq!(
            super::exit_settle_grace(Duration::from_secs(300), false),
            super::NORMAL_EXIT_SETTLE_GRACE
        );
    }

    #[test]
    fn session_failure_message_distinguishes_launch_and_commit_errors() {
        assert_eq!(
            super::session_failure_message("启动游戏失败：拒绝访问"),
            "启动游戏失败"
        );
        assert_eq!(
            super::session_failure_message("读取存档目录失败"),
            "游戏会话结束，但存档版本提交失败"
        );
        let elevation = std::io::Error::from_raw_os_error(740);
        assert!(super::format_spawn_error(&elevation).contains("管理员权限"));
    }

    #[test]
    fn precheck_validates_lifecycle_body_executable_traversal_and_save_profile() {
        use crate::domain::{SaveProfile, SaveScope};

        let dir = temp_root();
        let game_dir = dir.join("game-ok");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::write(game_dir.join("run.exe"), b"exe").unwrap();
        let save_dir = dir.join("saves");
        std::fs::create_dir_all(&save_dir).unwrap();

        // 1. 正常 Active + 有效 SaveProfile -> 可启动且 save_profile_ready = true
        let mut active_game = Game::new_pending("OK", game_dir.to_string_lossy(), "run.exe");
        let profile = SaveProfile::new(
            active_game.game_uid.clone(),
            "hash".into(),
            vec![SaveScope::new_manual(save_dir.to_string_lossy().into_owned())],
            90,
            "0".into(),
        );
        active_game.activate(profile.profile_id.clone());

        // 2. PendingSetup + 缺失目录/EXE
        let mut broken = Game::new_pending("Broken", dir.join("missing").to_string_lossy(), "missing.exe");
        broken.game_uid = "uid-broken".into();

        // 3. 路径穿越相对 EXE
        let mut traversal = Game::new_pending("Traversal", game_dir.to_string_lossy(), "../escape.exe");
        traversal.game_uid = "uid-traversal".into();
        traversal.lifecycle = GameLifecycle::Active;

        // 4. 跳过存档保护的 Active 游戏 -> 可启动但 save_profile_ready = false
        let mut unprotected = Game::new_pending("NoSave", game_dir.to_string_lossy(), "run.exe");
        unprotected.game_uid = "uid-nosave".into();
        unprotected.lifecycle = GameLifecycle::Active;
        unprotected.save_protection_skipped = true;

        let store = AppStore {
            games: vec![active_game.clone(), broken, traversal, unprotected],
            save_profiles: vec![profile],
            ..AppStore::default()
        };

        let ok = LaunchService::precheck(&store, &active_game.game_uid).unwrap();
        assert!(ok.can_launch);
        assert!(ok.body_directory_exists && ok.executable_exists && ok.save_profile_ready);
        assert_eq!(ok.valid_scope_count, 1);
        assert!(ok.issues.is_empty());

        let bad = LaunchService::precheck(&store, "uid-broken").unwrap();
        assert!(!bad.can_launch);
        assert!(bad.issues.iter().any(|i| i.contains("尚未完成设置")));
        assert!(bad.issues.iter().any(|i| i.contains("本体目录不存在")));
        assert!(bad.issues.iter().any(|i| i.contains("启动程序不存在")));

        let esc = LaunchService::precheck(&store, "uid-traversal").unwrap();
        assert!(!esc.can_launch);
        assert!(esc.issues.iter().any(|i| i.contains("上级目录")));

        let nosave = LaunchService::precheck(&store, "uid-nosave").unwrap();
        assert!(nosave.can_launch);
        assert!(!nosave.save_profile_ready);
        assert_eq!(nosave.valid_scope_count, 0);

        assert!(LaunchService::precheck(&store, "non-existent").is_err());
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn has_running_process_in_directory_blocks_external_duplicate_instance() {
        let dir = temp_root();
        let game_dir = dir.join("game-dup");
        std::fs::create_dir_all(&game_dir).unwrap();
        let executable = game_dir.join("game_dup_probe.exe");
        let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        std::fs::copy(
            PathBuf::from(system_root).join("System32").join("PING.EXE"),
            &executable,
        )
        .expect("copy ping.exe");

        assert!(!super::has_running_process_in_directory(&dir.join("missing")));
        assert!(!super::has_running_process_in_directory(&game_dir));

        let mut child = Command::new(&executable)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn external game process");

        assert!(
            super::has_running_process_in_directory(&game_dir),
            "目录内存在外部存活进程时必须检出以阻止双开"
        );

        let _ = child.kill();
        let _ = child.wait();
        assert!(
            !super::has_running_process_in_directory(&game_dir),
            "外部进程退出后应恢复允许启动"
        );
    }

    #[test]
    fn load_latest_session_context_reads_updated_keep_versions_and_baseline() {
        use crate::domain::{SaveProfile, SaveScope};

        let dir = temp_root();
        let state = test_state(&dir);
        let mut game = Game::new_pending("Sample", dir.to_string_lossy(), "run.exe");
        let mut profile = SaveProfile::new(
            game.game_uid.clone(),
            "hash".into(),
            vec![SaveScope::new_manual(dir.to_string_lossy().into_owned())],
            90,
            "0".into(),
        );
        profile.keep_versions = 5;
        game.activate(profile.profile_id.clone());
        let uid = game.game_uid.clone();

        {
            let mut store = state.store.lock().unwrap();
            store.games.push(game);
            store.save_profiles.push(profile);
        }

        // 模拟运行期间保留数被改成 12，且基线指针指向新版本 v2
        {
            let mut store = state.store.lock().unwrap();
            store.save_profiles[0].keep_versions = 12;
            store.save_versions.push(SaveVersion {
                version_id: "v2".into(),
                game_uid: uid.clone(),
                created_at: "200".into(),
                files: Vec::new(),
                total_bytes: 0,
                parent_version_id: None,
            });
            store.games[0].latest_save_version_id = Some("v2".into());
        }

        let (_, fresh_profile, fresh_latest) =
            super::load_latest_session_context(&state, &uid).expect("应读到最新上下文");
        assert_eq!(fresh_profile.unwrap().keep_versions, 12);
        assert_eq!(fresh_latest.unwrap().version_id, "v2");
    }

    #[test]
    fn transient_commit_lock_retry_recovers_on_sharing_violation_and_stops_on_fatal_error() {
        assert!(super::is_transient_commit_lock_error(
            "读取存档文件失败：另一个程序正在使用此文件，进程无法访问。 (os error 32)"
        ));
        assert!(super::is_transient_commit_lock_error(
            "The process cannot access the file because it is being used by another process"
        ));
        assert!(super::is_transient_commit_lock_error("拒绝访问 (os error 5)"));
        assert!(!super::is_transient_commit_lock_error("存档目录不存在"));

        let mut attempts = 0usize;
        let mut retries = Vec::new();
        let recovered = super::retry_transient_commit(
            &[Duration::ZERO, Duration::ZERO, Duration::ZERO],
            |attempt, total| retries.push((attempt, total)),
            || {
                attempts += 1;
                if attempts < 3 {
                    Err("读取存档失败 (os error 32)".to_string())
                } else {
                    Ok("committed")
                }
            },
        );
        assert_eq!(recovered.unwrap(), "committed");
        assert_eq!(attempts, 3);
        assert_eq!(retries, vec![(1, 3), (2, 3)]);

        let mut fatal_attempts = 0usize;
        let fatal = super::retry_transient_commit(
            &[Duration::ZERO, Duration::ZERO],
            |_, _| panic!("非占用类错误不应重试"),
            || -> Result<(), String> {
                fatal_attempts += 1;
                Err("磁盘空间不足".to_string())
            },
        );
        assert!(fatal.is_err());
        assert_eq!(fatal_attempts, 1);
    }
}
