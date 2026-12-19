pub mod app_state;
pub mod commands;
mod cover_protocol;
pub mod domain;
mod events;
mod logging;
pub mod repositories;
pub mod services;
#[cfg(test)]
mod test_support;

use app_state::AppState;
use repositories::{GameRepository, LibraryConfigRepository, SaveRepository, TaskRepository};
use services::{
    learning::cleanup_stale_captures, BodyPackageService, CoverCaptureService,
    GameBodyInstallService, GameBodyUpdateService, GameRemovalService, InstanceService,
    LaunchService,
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};
use tauri::{Emitter, Manager};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    match InstanceService::acquire_or_focus_existing() {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            eprintln!("GameSaver 单实例检查失败：{error}");
            return;
        }
    }
    let result = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .on_window_event(|window, event| {
            let tauri::WindowEvent::CloseRequested { api, .. } = event else {
                return;
            };
            if window.label() != "main" {
                return;
            }
            let app = window.app_handle();
            #[cfg(target_os = "windows")]
            if window.label() == "main" {
                services::window_placement::save_main_window(app);
            }
            let Some(state) = app.try_state::<AppState>() else {
                // setup 尚未注册状态时无从判断，保守放行。
                return;
            };
            if state.exit_confirmed() {
                return;
            }
            let running = state.running_game_count();
            let active_tasks = state.active_background_task_count();
            if running == 0 && active_tasks == 0 {
                return;
            }
            api.prevent_close();
            logging::info(format!(
                "拦截关闭请求：{running} 个游戏正在运行，{active_tasks} 项后台任务未结束，等待用户确认"
            ));
            let _ = app.emit(
                "app-exit-blocked",
                serde_json::json!({ "runningCount": running, "activeTaskCount": active_tasks }),
            );
        })
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            if let Err(error) = logging::init(&data_dir) {
                eprintln!("GameSaver 日志系统初始化失败：{error}");
            }
            logging::install_panic_hook();
            logging::info(format!("应用启动，数据目录：{}", data_dir.display()));
            #[cfg(target_os = "windows")]
            services::window_placement::show_main_window(app.handle(), &data_dir)?;
            #[cfg(not(target_os = "windows"))]
            if let Some(window) = app.get_webview_window("main") {
                window.show()?;
            }
            cleanup_stale_captures(app.handle());
            if let Some(outcome) =
                services::library_service::LibraryMigration::recover(&data_dir, |source, target| {
                    let mut store = GameRepository::load(app.handle())?;
                    services::LibraryService::rewrite_paths_in_place(&mut store, source, target)?;
                    GameRepository::persist(app.handle(), &store)
                })
                .map_err(|error| format!("游戏库迁移恢复失败，已保留原库与新库：{error}"))?
            {
                if let Some(warning) = outcome.warning {
                    logging::warn(warning);
                } else {
                    logging::info("未完成的游戏库迁移已恢复并收尾");
                }
            }
            let library_root = LibraryConfigRepository::resolve_root(&data_dir)
                .map_err(|error| format!("解析游戏库根目录失败：{error}"))?;
            let games_root = library_root.join("games");
            let body_package_root = library_root.join("body-packages");
            if let Err(error) = BodyPackageService::cleanup_temporary_packages(&body_package_root) {
                logging::error(format!("本体包临时文件清理失败：{error}"));
                eprintln!("GameSaver 本体包临时文件清理失败：{error}");
            }
            let mut store = GameRepository::load(app.handle())?;
            let save_restores_recovered =
                match SaveRepository::recover_restore_journals(&data_dir, &mut store) {
                    Ok(()) => true,
                    Err(error) => {
                        logging::error(format!("存档恢复事务未收尾，现场已保留：{error}"));
                        false
                    }
                };
            let cloud_installs_recovered = match GameBodyInstallService::recover_pending_installs(
                &games_root,
                &body_package_root,
                &store,
            ) {
                Ok(_) => true,
                Err(error) => {
                    logging::error(format!("云端安装事务恢复未完成，相关游戏暂时锁定：{error}"));
                    false
                }
            };
            let pending_install_games =
                GameBodyInstallService::pending_install_game_uids(&games_root)?;
            let removed_restore_archives =
                match GameBodyUpdateService::cleanup_removed_restore_archives(&games_root) {
                    Ok(paths) => paths,
                    Err(error) => {
                        logging::error(format!("清理已取消功能的本体恢复副本失败：{error}"));
                        Vec::new()
                    }
                };
            let removal_notices = GameRemovalService::recover_pending(
                &library_root,
                &mut store,
                |candidate| GameRepository::persist(app.handle(), candidate),
                |versions| SaveRepository::collect_garbage_in_library(&library_root, versions),
            )?;
            if !removed_restore_archives.is_empty() {
                let removed = removed_restore_archives
                    .iter()
                    .map(|path| {
                        path.to_string_lossy()
                            .replace('/', "\\")
                            .trim_end_matches('\\')
                            .to_ascii_lowercase()
                    })
                    .collect::<HashSet<_>>();
                let mut cleaned = store.clone();
                for version in &mut cleaned.body_versions {
                    let archive = version
                        .archive_path
                        .replace('/', "\\")
                        .trim_end_matches('\\')
                        .to_ascii_lowercase();
                    if removed.contains(&archive) {
                        version.archive_path.clear();
                    }
                }
                if let Err(error) = GameRepository::persist(app.handle(), &cleaned) {
                    logging::error(format!("清理本体恢复副本记录失败：{error}"));
                } else {
                    store = cleaned;
                }
            }
            let referenced_packages = store
                .body_versions
                .iter()
                .filter_map(|version| version.package_path.as_deref())
                .map(|path| {
                    path.replace('\\', "/")
                        .trim_end_matches('/')
                        .to_ascii_lowercase()
                })
                .collect::<HashSet<_>>();
            if cloud_installs_recovered {
                if let Err(error) = BodyPackageService::cleanup_orphan_packages(
                    &body_package_root,
                    &referenced_packages,
                ) {
                    logging::error(format!("孤立本体包清理失败：{error}"));
                    eprintln!("GameSaver 孤立本体包清理失败：{error}");
                }
            }
            let tasks_path = TaskRepository::path(&data_dir);
            let tasks = match TaskRepository::load(&tasks_path) {
                Ok(tasks) => tasks,
                Err(error) => {
                    logging::error(format!("任务记录读取失败，将以空任务列表启动：{error}"));
                    eprintln!("GameSaver 任务记录读取失败，将以空任务列表启动：{error}");
                    HashMap::new()
                }
            };
            if let Err(error) = TaskRepository::persist(&tasks_path, &tasks) {
                logging::error(format!("任务恢复状态写入失败：{error}"));
                eprintln!("GameSaver 任务恢复状态写入失败：{error}");
            }
            let interrupted_adds = tasks
                .values()
                .filter(|task| {
                    task.task_type == "add_game" && task.status != domain::TaskStatus::Success
                })
                .filter_map(|task| task.game_uid.clone())
                .collect::<Vec<_>>();
            if let Err(error) = services::AddGameService::recover_interrupted(
                &games_root,
                &store,
                &interrupted_adds,
            ) {
                logging::error(format!("中断的添加游戏任务恢复未完成，现场已保留：{error}"));
            }
            let committed_archives = store
                .body_versions
                .iter()
                .map(|version| {
                    version
                        .archive_path
                        .replace('/', "\\")
                        .trim_end_matches('\\')
                        .to_ascii_lowercase()
                })
                .collect::<HashSet<_>>();
            let updates_recovered = save_restores_recovered && match GameBodyUpdateService::recover_pending_updates_with(
                &games_root,
                &committed_archives,
                |uid, _| {
                    let mut candidate = store.clone();
                    GameBodyUpdateService::clear_missing_archives(
                        &games_root,
                        uid,
                        &mut candidate.body_versions,
                    )?;
                    GameRepository::persist(app.handle(), &candidate)?;
                    store = candidate;
                    Ok(())
                },
            ) {
                Ok(()) => true,
                Err(error) => {
                    logging::error(format!("游戏更新恢复失败，已暂停历史本体清理：{error}"));
                    false
                }
            };
            if updates_recovered {
                if let Err(error) = GameBodyUpdateService::cleanup_archived_body_versions(
                    &games_root,
                    &mut store.body_versions,
                ) {
                    logging::error(format!("清理历史游戏本体失败：{error}"));
                    eprintln!("GameSaver 清理历史游戏本体失败：{error}");
                }
            }
            // 存档恢复被强杀会在用户的存档目录里留下工作目录（`.gamesaver-restore-*` /
            // `.gamesaver-rollback-*`）。这里清的是上一次进程留下的，此刻还没进入运行期、
            // 没有恢复任务在跑，不存在与进行中的恢复抢文件。
            if save_restores_recovered {
                if let Err(error) = SaveRepository::recover_interrupted_restores(&store.save_profiles) {
                    logging::error(format!("存档恢复残留清理失败：{error}"));
                    eprintln!("GameSaver 存档恢复残留清理失败：{error}");
                }
            }
            // 同理：云端安装游戏被强杀会留下 `.{game_uid}.cloud-installing` 暂存目录，而重装
            // 时「暂存目录已存在就拒绝」的判据会让那个游戏永久装不上。这里同样只可能清到上
            // 一次进程的残留（此刻没有任何安装任务在跑）。
            if cloud_installs_recovered {
                if let Err(error) =
                    BodyPackageService::cleanup_interrupted_cloud_installs(&games_root)
                {
                    logging::error(format!("云端安装暂存目录清理失败：{error}"));
                    eprintln!("GameSaver 云端安装暂存目录清理失败：{error}");
                }
            }
            if let Err(error) = GameRepository::persist(app.handle(), &store) {
                logging::error(format!("清理历史游戏本体记录失败：{error}"));
                eprintln!("GameSaver 清理历史游戏本体记录失败：{error}");
            }
            let pending_updates =
                services::game_body_update_service::pending_updates_at_startup(&games_root, &tasks);
            let state = AppState::new(store, library_root, tasks, PathBuf::from(tasks_path));
            for uid in &pending_updates {
                state.finish_game_update(uid, true);
            }
            for uid in GameRemovalService::pending_game_uids(&state.library_root_path()?)? {
                state.finish_game_removal(&uid, true);
            }
            for uid in pending_install_games {
                state.claim_operation(&uid, "游戏安装事务待恢复")?;
            }
            app.manage(state);
            commands::game_commands::record_recovered_game_removals(app.handle(), removal_notices);
            services::game_body_update_service::record_pending_updates(
                app.handle(),
                pending_updates,
            );
            // 注入事件推送器：此后任务与游戏运行时状态的变化会主动推给前端，
            // 各组件的高频轮询因此得以降级为低频兜底。
            //
            // 推送器构造成装箱函数指针而不是把 `AppHandle` 存进 `AppState`：后者会让
            // 链接器把整条 Tauri 窗口运行时拉进单元测试二进制，测试直接启动失败。
            if let Some(state) = app.try_state::<AppState>() {
                let handle = app.handle().clone();
                state.attach_event_emitter(Box::new(move |event, payload| {
                    if let Err(error) = handle.emit(event, payload) {
                        logging::error(format!("推送事件 {event} 失败：{error}"));
                    }
                }));
            }
            // 接回上次仍在运行的游戏会话：应用退出不会带走游戏进程，重启后若不接手，
            // 用户会以为可以再次启动，同一份存档于是被两个进程同时写；而这场游玩结束
            // 时也不会再有人提交存档版本。
            //
            // 必须晚于推送器注入 —— 重建会改写运行标记与任务记录，前端正是靠这些事件
            // 才知道「这个游戏其实还在跑」。返回的 uid 列表只对测试有意义，此处忽略。
            if let Some(state) = app.try_state::<AppState>() {
                LaunchService::restore_running_sessions(app.handle(), &state);
            }
            if let Err(error) = CoverCaptureService::start_global_listener(app.handle().clone()) {
                logging::error(format!("全局截图快捷键初始化失败：{error}"));
            }
            Ok(())
        })
        .register_uri_scheme_protocol("gamesaver-cover", cover_protocol::handle_cover_request)
        .invoke_handler(tauri::generate_handler![
            commands::game_commands::list_games,
            commands::game_commands::get_game,
            commands::game_commands::rename_game,
            commands::game_commands::save_game_cover,
            commands::game_commands::arm_game_cover_capture,
            commands::game_commands::discard_game_cover_capture,
            commands::game_commands::get_game_cover,
            commands::game_commands::get_game_cover_path,
            commands::game_commands::get_game_cover_paths,
            commands::game_commands::remove_game_from_library,
            commands::game_commands::retry_game_removal,
            commands::game_commands::get_game_detail_view,
            commands::add_game_commands::inspect_add_game_source,
            commands::add_game_commands::start_add_game_task,
            commands::task_commands::get_task,
            commands::task_commands::list_tasks,
            commands::task_commands::cancel_task,
            commands::task_commands::delete_tasks,
            commands::save_commands::start_save_learning_task,
            commands::save_commands::get_pending_game_setup,
            commands::save_commands::start_save_candidate_verification_task,
            commands::save_commands::start_finish_save_learning_task,
            commands::save_commands::cancel_save_learning,
            commands::save_commands::confirm_save_profile,
            commands::save_commands::finish_add_game_without_save_protection,
            commands::save_commands::get_save_profile,
            commands::save_commands::preview_save_scopes,
            commands::save_commands::update_save_profile_keep_versions,
            commands::save_commands::rebind_save_scope,
            commands::save_commands::discard_pending_game,
            commands::save_commands::open_path_in_explorer,
            commands::save_commands::get_default_save_exclusions,
            commands::launch_commands::precheck_game_launch,
            commands::launch_commands::launch_game,
            commands::launch_commands::get_game_runtime,
            commands::launch_commands::list_save_versions,
            commands::save_version_commands::backup_save_now,
            commands::save_version_commands::restore_save_version,
            commands::save_version_commands::delete_save_version,
            commands::save_version_commands::prune_save_versions,
            commands::game_body_commands::list_game_body_versions,
            commands::game_body_commands::update_game_body,
            commands::game_body_commands::retry_game_body_update,
            commands::game_body_commands::package_game_body,
            commands::game_body_commands::delete_game_body_package,
            commands::game_body_commands::uninstall_game_body,
            commands::baidu_commands::get_baidu_status,
            commands::baidu_commands::get_cached_cloud_games,
            commands::baidu_commands::list_cloud_games,
            commands::baidu_commands::get_cloud_game_cover,
            commands::baidu_commands::get_cloud_game_cover_path,
            commands::baidu_commands::get_cloud_game_cover_paths,
            commands::baidu_commands::install_cloud_game,
            commands::baidu_commands::list_remote_body_packages,
            commands::baidu_commands::repair_cloud_body_manifest,
            commands::baidu_commands::upload_game_body_package,
            commands::baidu_commands::download_game_body_package,
            commands::baidu_config_commands::get_baidu_config,
            commands::baidu_config_commands::save_baidu_config,
            commands::baidu_config_commands::build_baidu_authorize_url,
            commands::baidu_config_commands::open_baidu_authorize_page,
            commands::baidu_config_commands::open_baidu_developer_page,
            commands::baidu_config_commands::exchange_baidu_code,
            commands::baidu_config_commands::set_baidu_auto_upload,
            commands::baidu_commands::get_baidu_quota,
            commands::baidu_commands::delete_remote_body_package,
            commands::diagnostics_commands::report_frontend_error,
            commands::app_commands::confirm_app_exit,
            commands::admin_commands::get_elevation_status,
            commands::admin_commands::restart_as_admin,
            commands::library_commands::get_library_settings,
            commands::library_commands::get_library_storage_overview,
            commands::library_commands::start_set_library_root_task,
            commands::library_commands::resume_library_migration_task,
            commands::cloud_account_commands::get_cloud_account_status,
            commands::cloud_account_commands::start_upload_cloud_account_task,
            commands::cloud_account_commands::start_download_cloud_account_task,
            commands::baidu_config_commands::update_baidu_save_sync_settings,
            commands::cloud_save_commands::get_cloud_save_status,
            commands::cloud_save_commands::get_cloud_save_overview,
            commands::cloud_save_commands::list_cloud_save_versions,
            commands::cloud_save_commands::start_upload_save_version_task,
            commands::cloud_save_commands::start_restore_cloud_save_task,
            commands::cloud_save_commands::delete_cloud_save_version
        ])
        .run(tauri::generate_context!());
    if let Err(error) = result {
        logging::error(format!("Tauri 运行失败：{error}"));
        eprintln!("GameSaver 运行失败：{error}");
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    /// 前端一律不得直接使用 `window.confirm`。
    ///
    /// Tauri 的 dialog 插件在初始化时会把它换成一个 async 函数：
    ///
    /// ```text
    /// window.confirm = async function (message) {
    ///   return await invoke("plugin:dialog|confirm", { message });
    /// };
    /// ```
    ///
    /// 而插件 2.7.x **只注册了 open / save / message 三个命令，没有 `confirm`** —— 这个调用
    /// 必然被运行期拒绝（日志里是 `Command plugin:dialog|confirm not allowed by ACL`），却
    /// 仍然返回一个 **Promise**。于是 `if (!window.confirm(...)) return` 这种同步写法全部静默
    /// 失效：`!Promise` 恒为 false，那个 `return` 一次都不会执行 —— 彻底删除、有游戏在运行时
    /// 退出、删除云端版本这类不可逆操作会**不问用户、直接执行**。
    ///
    /// 所以前端统一走 `src/api.ts` 的 `confirmAction()`（内部调已授权的
    /// `plugin:dialog|message`，且必须 `await`）。这条测试就是防止有人再写回去。
    #[test]
    fn frontend_never_uses_window_confirm() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src");
        let mut offenders = Vec::new();
        collect_window_confirm_offenders(&root, &mut offenders);
        assert!(
            offenders.is_empty(),
            "前端不得直接使用 window.confirm —— 它在 Tauri 里返回 truthy 的 Promise，会让同步守卫静默失效。请改用 api.ts 的 confirmAction()：{offenders:#?}"
        );
    }

    fn collect_window_confirm_offenders(dir: &Path, offenders: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_window_confirm_offenders(&path, offenders);
                continue;
            }
            if !matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("ts" | "vue")
            ) {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            // 注释里提到它是允许的（`api.ts` 的说明就靠这个），只禁止真正的调用。
            let calls_it = text.lines().any(|line| {
                let trimmed = line.trim_start();
                let commented = trimmed.starts_with("//")
                    || trimmed.starts_with('*')
                    || trimmed.starts_with("/*");
                !commented && line.contains("window.confirm")
            });
            if calls_it {
                offenders.push(path);
            }
        }
    }

    /// 命令层不许再把网络调用留在**同步**命令里。
    ///
    /// 背景（`docs/command-blocking-audit-2026-09-14.md` 的 F3）：`#[tauri::command]` 的同步
    /// 版本在调用线程里直接执行函数体（tauri-macros `command/wrapper.rs` 的 `body_blocking`），
    /// 而 IPC 是在 Tauri 主线程上进入的（WebView2 的 `add_WebMessageReceived` 回调在创建
    /// webview 的线程上触发）。于是同步命令里任何一次网络往返都会让窗口消息循环与后续所有
    /// IPC 一起停摆 —— 而 `baidu_netdisk_service` 的客户端连接超时 20 秒、总超时 120 秒，
    /// 一次卡顿就是分钟量级。
    ///
    /// 约定：命令体只留 `run_blocking(move || xxx_blocking(app)).await` 一行，阻塞实现放在
    /// 同文件的 `xxx_blocking` 里（`run_blocking` 见 `commands/mod.rs`）。这条测试就是防止
    /// 有人再往同步命令里塞网络调用。
    #[test]
    fn commands_never_call_the_network_on_the_main_thread() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands");
        let mut offenders = Vec::new();
        collect_sync_network_commands(&dir, &mut offenders);
        assert!(
            offenders.is_empty(),
            "同步命令里不得出现网络调用 —— 同步命令执行在 Tauri 主线程上，而网络客户端总超时 \
             120 秒，会连带冻结窗口消息循环与其他所有 IPC。请改成 \
             `run_blocking(move || xxx_blocking(app)).await`（见 commands/mod.rs）：{offenders:#?}"
        );
    }

    /// 命令层同样不许把**批量删除**留在同步命令的主线程上。
    ///
    /// `remove_dir_all` 删的是整棵目录树：托管本体、待放弃的隔离目录都可能是 GB 级
    /// （实测单个游戏 7.3 GB / 20,717 个文件）。允许的写法是把它放进 `thread::spawn` 的
    /// 闭包里 —— `remove_game_from_library` 的任务化与 `discard_pending_game` 的后台清理
    /// 都是这个形状，所以这里只查**落在后台闭包之外**的那些调用。
    ///
    /// 只查 `remove_dir_all`：删单个文件是有界的，代价可以忽略。
    #[test]
    fn commands_never_delete_directory_trees_on_the_main_thread() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands");
        let mut offenders = Vec::new();
        collect_main_thread_deletions(&dir, &mut offenders);
        assert!(
            offenders.is_empty(),
            "同步命令体内不得直接删除目录树 —— 它可能是 GB 级的本体，会把 Tauri 主线程\
             （连同窗口消息循环与后续所有 IPC）一起按停。请放进 thread::spawn 的闭包里，\
             或照 remove_game_from_library 任务化：{offenders:#?}"
        );
    }

    /// 每次网络都要先拿到 client，所以这些入口出现在命令体内就说明这一层会真的发请求。
    const NETWORK_MARKERS: [&str; 5] = [
        "load_baidu_client(",
        "BaiduNetdiskClient::",
        "Client::builder(",
        "reqwest::blocking",
        ".send()",
    ];

    /// 体内直接命中这些名字时网络在下一层（服务层），逐个人工确认过，标记在这里。
    const SERVICE_NETWORK_MARKERS: [&str; 9] = [
        "BaiduAuthService::exchange_code(",
        "CloudSaveService::get_sync_status(",
        "CloudSaveService::get_overview(",
        "CloudSaveService::fetch_manifest(",
        "CloudSaveService::delete_cloud_version(",
        "CloudSaveService::upload_",
        "CloudSaveService::download_",
        "CloudSaveService::restore",
        "list_account_files(",
    ];

    /// 遍历 `src/commands/*.rs` 里的每个 `#[tauri::command]`，把
    /// （文件名、命令名、是否 async、整个函数体）交给回调。
    fn for_each_command(dir: &Path, mut visit: impl FnMut(&str, &str, bool, &str)) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_rust = path.extension().and_then(|value| value.to_str()) == Some("rs");
            let is_module_root =
                path.file_name().and_then(|value| value.to_str()) == Some("mod.rs");
            if !is_rust || is_module_root {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let file = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("?")
                .to_string();
            let lines = text.lines().collect::<Vec<_>>();
            for (index, line) in lines.iter().enumerate() {
                if !line.trim_start().starts_with("#[tauri::command") {
                    continue;
                }
                let Some(rest) = lines.get(index + 1..) else {
                    continue;
                };
                let Some(signature) = rest
                    .iter()
                    .position(|candidate| {
                        let candidate = candidate.trim_start();
                        candidate.starts_with("pub fn ") || candidate.starts_with("pub async fn ")
                    })
                    .map(|offset| index + 1 + offset)
                else {
                    continue;
                };
                let Some(body) = rust_function_body(&lines, signature) else {
                    continue;
                };
                visit(
                    &file,
                    &command_name(lines[signature]),
                    lines[signature].contains("pub async fn"),
                    &body,
                );
            }
        }
    }

    fn collect_sync_network_commands(dir: &Path, offenders: &mut Vec<String>) {
        for_each_command(dir, |file, name, is_async, body| {
            // async 命令已经把阻塞工作交给阻塞线程池（`run_blocking`），无需再查。
            if is_async {
                return;
            }
            let code = strip_rust_comments(body);
            let marker = NETWORK_MARKERS
                .iter()
                .chain(SERVICE_NETWORK_MARKERS.iter())
                .find(|marker| code.contains(**marker));
            if let Some(marker) = marker {
                offenders.push(format!("{file}:{name}（体内含 `{marker}`，但不是 async）"));
            }
        });
    }

    fn collect_main_thread_deletions(dir: &Path, offenders: &mut Vec<String>) {
        for_each_command(dir, |file, name, is_async, body| {
            if is_async {
                return;
            }
            let code = strip_rust_comments(body);
            if let Some(marker) = deletion_outside_background(&code) {
                offenders.push(format!(
                    "{file}:{name}（体内含 `{marker}`，且不在 thread::spawn 闭包内）"
                ));
            }
        });
    }

    /// 返回第一个**落在后台闭包之外**的 `remove_dir_all`；全在 `thread::spawn` /
    /// `spawn_blocking` 的闭包内则返回 `None`。
    fn deletion_outside_background(code: &str) -> Option<&'static str> {
        const MARKER: &str = "remove_dir_all(";
        let characters = code.chars().collect::<Vec<_>>();
        let zones = background_zones(&characters);
        let needle = MARKER.chars().collect::<Vec<_>>();
        let mut index = 0usize;
        while index + needle.len() <= characters.len() {
            if characters[index..index + needle.len()] == needle[..] {
                if !zones
                    .iter()
                    .any(|(start, end)| index >= *start && index < *end)
                {
                    return Some(MARKER);
                }
                index += needle.len();
            } else {
                index += 1;
            }
        }
        None
    }

    /// 找出 `thread::spawn` / `spawn_blocking` 的闭包在函数体里覆盖的字符区间。
    fn background_zones(characters: &[char]) -> Vec<(usize, usize)> {
        let mut zones = Vec::new();
        for needle_text in ["thread::spawn", "spawn_blocking"] {
            let needle = needle_text.chars().collect::<Vec<_>>();
            let mut index = 0usize;
            while index + needle.len() <= characters.len() {
                if characters[index..index + needle.len()] != needle[..] {
                    index += 1;
                    continue;
                }
                let after = index + needle.len();
                // 闭包体从 needle 之后的第一个 `{` 开始（中间只会有 `move ||` 之类）。
                let Some(open) =
                    (after..characters.len()).find(|position| characters[*position] == '{')
                else {
                    break;
                };
                // 但闭包体不一定写成块：`move || match fs::remove_dir_all(..) { .. }` 这种写法里
                // 调用出现在花括号**之前**，所以区间要从闭包体真正的开头算起 —— 有 `||` 就从它
                // 后面开始，否则退回第一个 `{`。
                let body_start = (after..open)
                    .find(|position| {
                        characters[*position] == '|'
                            && characters.get(*position + 1).copied() == Some('|')
                    })
                    .map(|position| position + 2)
                    .unwrap_or(open);
                let mut depth = 0i32;
                let mut close = None;
                for (offset, character) in characters[open..].iter().enumerate() {
                    match character {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                close = Some(open + offset);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                match close {
                    Some(close) => {
                        zones.push((body_start, close + 1));
                        index = close + 1;
                    }
                    None => break,
                }
            }
        }
        zones
    }

    fn command_name(signature: &str) -> String {
        signature
            .split("fn ")
            .nth(1)
            .and_then(|rest| rest.split(['(', ' ']).next())
            .unwrap_or("?")
            .to_string()
    }

    /// 从签名行开始做花括号配对，取出整个函数（含签名）。
    fn rust_function_body(lines: &[&str], start: usize) -> Option<String> {
        let mut depth = 0i32;
        let mut started = false;
        let mut body = String::new();
        for line in lines.get(start..)? {
            for character in line.chars() {
                match character {
                    '{' => {
                        depth += 1;
                        started = true;
                    }
                    '}' => depth -= 1,
                    _ => {}
                }
            }
            body.push_str(line);
            body.push('\n');
            if started && depth <= 0 {
                return Some(body);
            }
        }
        None
    }

    /// 去掉行注释、块注释与字符串字面量之后再匹配标记。
    ///
    /// 必须去注释：代码里到处是「它调用 load_baidu_client」这类说明文字，把注释当代码会让
    /// 这条守卫天天误报；字符串里同理（错误文案可能提到函数名或路径）。
    fn strip_rust_comments(text: &str) -> String {
        let characters = text.chars().collect::<Vec<_>>();
        let mut output = String::new();
        let mut index = 0usize;
        while index < characters.len() {
            let current = characters[index];
            let next = characters.get(index + 1).copied().unwrap_or('\0');
            match (current, next) {
                ('/', '/') => {
                    while index < characters.len() && characters[index] != '\n' {
                        index += 1;
                    }
                }
                ('/', '*') => {
                    index += 2;
                    while index < characters.len()
                        && !(characters[index] == '*'
                            && character_at(&characters, index + 1) == '/')
                    {
                        if characters[index] == '\n' {
                            output.push('\n');
                        }
                        index += 1;
                    }
                    index += 2;
                }
                ('"', _) => {
                    index += 1;
                    while index < characters.len() && characters[index] != '"' {
                        if characters[index] == '\\' {
                            index += 1;
                        }
                        index += 1;
                    }
                    index += 1;
                    output.push_str("\"\"");
                }
                _ => {
                    output.push(current);
                    index += 1;
                }
            }
        }
        output
    }

    fn character_at(characters: &[char], index: usize) -> char {
        characters.get(index).copied().unwrap_or('\0')
    }

    /// 核心跨端 DTO 的 JSON 线格式契约：守住 `#[serde(rename_all = "camelCase")]`
    /// 与前端 `src/api.ts` / `src/domain/game.ts` 依赖的关键字段名，防止无意改名导致运行期 `undefined`。
    #[test]
    fn core_dtos_serialize_expected_camel_case_wire_fields() {
        use crate::{
            commands::add_game_commands::{AddGameSourceInspection, ExecutableCandidate},
            domain::{
                AppTask, Game, SaveProfile, SaveScope, TaskCategory, TaskRetry, TaskStatus,
                TaskSummary,
            },
            services::{
                CloudSaveManifestVersion, CloudSaveOverview, CloudSaveSyncStatusView,
                LaunchPrecheck,
            },
        };

        let game = Game::new_pending("Demo", r"E:\Games\g1", "Game.exe");
        let game_json = serde_json::to_value(&game).unwrap();
        for key in [
            "gameUid",
            "gameKey",
            "displayName",
            "managedPath",
            "lifecycle",
            "health",
            "cloudStatus",
            "launch",
            "saveProfileId",
            "saveProtectionSkipped",
            "lastPlayedAt",
            "latestSaveVersionId",
        ] {
            assert!(game_json.get(key).is_some(), "Game 缺少字段 {key}: {game_json}");
        }
        assert!(game_json["launch"].get("executableRelativePath").is_some());

        let scope = SaveScope::new_manual(r"C:\Saves\Demo".into());
        let profile = SaveProfile::new(
            game.game_uid.clone(),
            "hash".into(),
            vec![scope],
            90,
            "1000".into(),
        );
        let profile_json = serde_json::to_value(&profile).unwrap();
        for key in ["profileId", "gameUid", "executableHash", "scopes", "keepVersions"] {
            assert!(profile_json.get(key).is_some(), "SaveProfile 缺少字段 {key}");
        }
        for key in [
            "rootType",
            "rootPath",
            "confirmedFiles",
            "includeDirectories",
            "excludePatterns",
            "excludeDirectories",
            "unknownFilePolicy",
        ] {
            assert!(
                profile_json["scopes"][0].get(key).is_some(),
                "SaveScope 缺少字段 {key}"
            );
        }

        let task = AppTask {
            task_id: "t1".into(),
            task_type: "sync_cloud_save".into(),
            category: Some(TaskCategory::CloudSaveSync),
            status: TaskStatus::Failed,
            progress: 40,
            message: "failed".into(),
            game_uid: Some(game.game_uid.clone()),
            result: Some(serde_json::json!({"heavy": true})),
            error: Some("net".into()),
            retry: Some(TaskRetry {
                operation: "sync_cloud_save".into(),
                game_uid: game.game_uid.clone(),
                game_key: None,
                version_id: Some("v1".into()),
                remote_path: None,
                remote_fs_id: None,
            }),
            created_at: "1000".into(),
            cancel_requested: false,
            cancellable: Some(true),
        };
        let task_json = serde_json::to_value(&task).unwrap();
        for key in [
            "taskId",
            "taskType",
            "category",
            "status",
            "progress",
            "message",
            "gameUid",
            "result",
            "error",
            "retry",
            "createdAt",
            "cancellable",
        ] {
            assert!(task_json.get(key).is_some(), "AppTask 缺少字段 {key}");
        }
        let summary_json = serde_json::to_value(TaskSummary::from(&task)).unwrap();
        assert!(summary_json.get("taskId").is_some());
        assert!(summary_json.get("retry").is_some());
        assert!(
            summary_json.get("result").is_none(),
            "TaskSummary 必须省略 result 负载"
        );

        let precheck = LaunchPrecheck {
            game_uid: game.game_uid.clone(),
            can_launch: true,
            body_directory_exists: true,
            executable_exists: true,
            save_profile_ready: true,
            valid_scope_count: 1,
            issues: vec![],
        };
        let precheck_json = serde_json::to_value(&precheck).unwrap();
        for key in [
            "gameUid",
            "canLaunch",
            "bodyDirectoryExists",
            "executableExists",
            "saveProfileReady",
            "validScopeCount",
            "issues",
        ] {
            assert!(precheck_json.get(key).is_some(), "LaunchPrecheck 缺少字段 {key}");
        }

        let overview = CloudSaveOverview {
            status: CloudSaveSyncStatusView {
                auto_sync_save: true,
                local_version_count: 1,
                cloud_version_count: 1,
                latest_local_created_at: Some("1000".into()),
                latest_cloud_created_at: Some("1000".into()),
                latest_cloud_version_id: Some("v1".into()),
                sync_state: "synced".into(),
                warnings: vec![],
                local_uncommitted_changes: false,
            },
            versions: vec![CloudSaveManifestVersion {
                version_id: "v1".into(),
                created_at: "1000".into(),
                package_path: "/apps/GameSaver/saves/demo/v1.zip".into(),
                package_fs_id: 1,
                package_size: 128,
                package_sha256: Some("a".repeat(64)),
                file_count: 1,
                total_bytes: 64,
                device_name: Some("PC".into()),
                parent_version_id: None,
            }],
        };
        let overview_json = serde_json::to_value(&overview).unwrap();
        for key in [
            "autoSyncSave",
            "localVersionCount",
            "cloudVersionCount",
            "latestLocalCreatedAt",
            "latestCloudCreatedAt",
            "latestCloudVersionId",
            "syncState",
            "warnings",
        ] {
            assert!(
                overview_json["status"].get(key).is_some(),
                "CloudSaveSyncStatusView 缺少字段 {key}"
            );
        }
        for key in [
            "versionId",
            "createdAt",
            "packagePath",
            "packageFsId",
            "packageSize",
            "packageSha256",
            "fileCount",
            "totalBytes",
            "deviceName",
        ] {
            assert!(
                overview_json["versions"][0].get(key).is_some(),
                "CloudSaveManifestVersion 缺少字段 {key}"
            );
        }

        let inspection = AddGameSourceInspection {
            source_path: r"D:\Games\Demo".into(),
            suggested_display_name: "Demo".into(),
            selected_executable: Some(r"D:\Games\Demo\Demo.exe".into()),
            candidates: vec![ExecutableCandidate {
                path: r"D:\Games\Demo\Demo.exe".into(),
                relative_path: "Demo.exe".into(),
                file_name: "Demo.exe".into(),
            }],
        };
        let inspection_json = serde_json::to_value(&inspection).unwrap();
        for key in [
            "sourcePath",
            "suggestedDisplayName",
            "selectedExecutable",
            "candidates",
        ] {
            assert!(
                inspection_json.get(key).is_some(),
                "AddGameSourceInspection 缺少字段 {key}"
            );
        }
        for key in ["path", "relativePath", "fileName"] {
            assert!(
                inspection_json["candidates"][0].get(key).is_some(),
                "ExecutableCandidate 缺少字段 {key}"
            );
        }
    }
}
