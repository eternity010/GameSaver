#![allow(dead_code)]

use gamesaver_next_lib::{
    app_state::AppState,
    domain::{AppTask, GameRuntimeStatus, TaskStatus},
    services::{process_service, TaskService},
};
use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

/// 将系统 `cmd.exe` 复制为目标游戏目录内的真实可执行文件。
///
/// 复制而非直接指向 System32 的原因是 `LaunchService` 与 `SaveLearningService` 都会严格校验
/// 可执行文件位于 `managed_path` 内，且进程树跟踪器依赖 `QueryFullProcessImageNameW` 判断
/// 进程是否归属于该游戏目录。
pub fn install_fake_game_exe(game_dir: &Path, exe_name: &str) -> PathBuf {
    fs::create_dir_all(game_dir).expect("create fake game directory");
    let target = game_dir.join(exe_name);
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let cmd_src = PathBuf::from(system_root).join("System32").join("cmd.exe");
    fs::copy(&cmd_src, &target).unwrap_or_else(|err| {
        panic!(
            "copy {} to {} failed: {err}",
            cmd_src.display(),
            target.display()
        )
    });
    target
}

/// 构造 `fake-game.exe`（cmd.exe）执行单段脚本后立即退出的参数列表。
pub fn cmd_args_script(script: &str) -> Vec<String> {
    vec!["/C".to_string(), script.to_string()]
}

/// 构造 `fake-game.exe` 驻留指定秒数后退出的参数列表（不依赖交互 stdin，适合无头测试）。
pub fn cmd_args_wait_seconds(seconds: u32) -> Vec<String> {
    let pings = seconds.saturating_add(1).max(2);
    cmd_args_script(&format!("ping -n {pings} 127.0.0.1 >NUL"))
}

/// 轮询等待任务到达终态（Success / Failed / Cancelled / Interrupted）。
pub fn wait_for_task_terminal(state: &AppState, task_id: &str, timeout: Duration) -> AppTask {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(task) = TaskService::get(state, task_id) {
            if matches!(
                task.status,
                TaskStatus::Success
                    | TaskStatus::Failed
                    | TaskStatus::Cancelled
                    | TaskStatus::Interrupted
            ) {
                return task;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for task {task_id} to reach terminal status"
        );
        thread::sleep(Duration::from_millis(30));
    }
}

/// 轮询等待游戏进入 Running 状态并返回其真实 PID。
pub fn wait_for_runtime_running(state: &AppState, game_uid: &str, timeout: Duration) -> u32 {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(runtime) = state.runtime_of(game_uid) {
            if runtime.status == GameRuntimeStatus::Running {
                if let Some(pid) = runtime.pid {
                    return pid;
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for game {game_uid} runtime to enter Running"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

/// 轮询等待指定游戏目录内的所有进程退出。
pub fn wait_until_directory_idle(managed_path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if process_service::find_processes_in_directory(managed_path).is_empty() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for processes in {} to exit",
            managed_path.display()
        );
        thread::sleep(Duration::from_millis(30));
    }
}

/// 兜底守卫：测试失败 panic 时仍保证清理目标目录内残留的伪游戏进程，防止僵尸进程锁死临时目录。
pub struct ProcessCleanupGuard {
    managed_path: PathBuf,
}

impl ProcessCleanupGuard {
    pub fn new(managed_path: PathBuf) -> Self {
        Self { managed_path }
    }
}

impl Drop for ProcessCleanupGuard {
    fn drop(&mut self) {
        let pids = process_service::find_processes_in_directory(&self.managed_path);
        for pid in pids {
            let _ = process_service::terminate_process(pid);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && !process_service::find_processes_in_directory(&self.managed_path).is_empty()
        {
            thread::sleep(Duration::from_millis(25));
        }
    }
}
