/// 非阻塞辅助进程（即使位于游戏安装目录内，也不应阻塞游戏会话退出，如崩溃上报器）
const NON_BLOCKING_HELPER_EXES: &[&str] = &[
    "werfault.exe",
    "wermgr.exe",
    "conhost.exe",
    "crashpad_handler.exe",
    "unitycrashhandler64.exe",
    "unitycrashhandler32.exe",
    "crashreportclient.exe",
    "bugsplathd.exe",
    "bugsplathd64.exe",
    "bsgbugreporter.exe",
    "ue4prereqsetup_x64.exe",
    "ueprereqsetup_x64.exe",
];

/// 游戏目录之外的已知合法外部运行时（例如外部 Java / Python / 模拟器启动的游戏）
const ALLOWED_EXTERNAL_RUNTIME_EXES: &[&str] = &[
    "java.exe",
    "javaw.exe",
    "dotnet.exe",
    "python.exe",
    "pythonw.exe",
    "node.exe",
    "nw.exe",
    "retroarch.exe",
    "dosbox.exe",
    "dosbox-x.exe",
    "scummvm.exe",
    "renpy.exe",
];

/// 平台客户端、覆盖层、浏览器与系统工具（绝不可纳入游戏进程树，也绝不可阻塞游戏退出）
const IGNORED_EXTERNAL_EXES: &[&str] = &[
    // 游戏平台与覆盖层（SteamAPI_RestartAppIfNecessary 等会以游戏为父进程拉起 Steam）
    "steam.exe",
    "steamwebhelper.exe",
    "steamservice.exe",
    "steamerrorreporter.exe",
    "gameoverlayui.exe",
    "gameoverlayui64.exe",
    "epicgameslauncher.exe",
    "epicwebhelper.exe",
    "eosoverlayrenderer-win64-shipping.exe",
    "eosoverlayrenderer-win32-shipping.exe",
    "eadesktop.exe",
    "eabackgroundservice.exe",
    "ealauncher.exe",
    "origin.exe",
    "upc.exe",
    "ubisoftconnect.exe",
    "uplaywebcore.exe",
    "galaxyclient.exe",
    "galaxyclientservice.exe",
    "goggalaxy.exe",
    "battle.net.exe",
    "agent.exe",
    "riotclientservices.exe",
    "riotclientux.exe",
    "riotclientuxrender.exe",
    "xboxapp.exe",
    "gamingservices.exe",
    "discord.exe",
    "playnite.desktopapp.exe",
    "playnite.fullscreenapp.exe",
    // 浏览器与 WebView
    "msedge.exe",
    "msedgewebview2.exe",
    "chrome.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "vivaldi.exe",
    "arc.exe",
    "iexplore.exe",
    "qqbrowser.exe",
    "360se.exe",
    // Windows Shell 与常见系统工具
    "explorer.exe",
    "svchost.exe",
    "dllhost.exe",
    "rundll32.exe",
    "regsvr32.exe",
    "conhost.exe",
    "openconsole.exe",
    "windowsterminal.exe",
    "werfault.exe",
    "wermgr.exe",
    "consent.exe",
    "smartscreen.exe",
    "runtimebroker.exe",
    "backgroundtaskhost.exe",
    "taskhostw.exe",
    "msiexec.exe",
    "notepad.exe",
    "calc.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "wscript.exe",
    "cscript.exe",
    "sc.exe",
    "net.exe",
    "net1.exe",
    "taskkill.exe",
    "wmic.exe",
    "timeout.exe",
    "ping.exe",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChildProcessRole {
    /// 纳入进程树且阻塞会话退出（游戏本体/真实子进程）
    Blocking,
    /// 纳入遥测进程树但不阻塞会话退出（如同目录内的崩溃上报器）
    NonBlockingTracked,
    /// 完全忽略（既不阻塞退出也不污染游戏文件/注册表遥测，如 Steam 客户端、浏览器、系统工具）
    Ignore,
}

pub(super) fn normalize_dos_lower(path: &str) -> String {
    path.trim()
        .trim_start_matches(r"\\?\")
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

pub(super) fn path_is_under(path_lower: &str, root_lower: &str) -> bool {
    if root_lower.is_empty() {
        return false;
    }
    path_lower == root_lower || path_lower.starts_with(&format!("{root_lower}\\"))
}

pub(super) fn exe_basename(dos_lower: &str) -> &str {
    dos_lower.rsplit('\\').next().unwrap_or(dos_lower)
}

pub(super) fn is_non_blocking_helper_exe(dos_lower: &str) -> bool {
    NON_BLOCKING_HELPER_EXES.contains(&exe_basename(dos_lower))
}

fn is_ignored_external_exe(dos_lower: &str) -> bool {
    IGNORED_EXTERNAL_EXES.contains(&exe_basename(dos_lower))
}

fn is_allowed_external_runtime_exe(dos_lower: &str) -> bool {
    ALLOWED_EXTERNAL_RUNTIME_EXES.contains(&exe_basename(dos_lower))
}

fn is_windows_system_path(dos_lower: &str) -> bool {
    dos_lower.contains(":\\windows\\")
}

/// 对会话内游戏进程派生的子进程进行角色判定：
/// 1. 位于 `install_root` 内的子进程默认纳入追踪（崩溃上报器类助手降级为非阻塞）；
/// 2. 显式命中该游戏配置可执行路径的进程纳入追踪；
/// 3. 位于 `install_root` 之外的子进程：仅放行常见外部运行时（Java/Python/模拟器等），
///    彻底隔离 Steam/Epic/浏览器/系统工具等常驻外部进程，防止阻塞退出与污染学习遥测。
pub(super) fn classify_child_process(
    dos_lower: &str,
    install_root_lower: &str,
    game_executables: &[String],
) -> ChildProcessRole {
    if !install_root_lower.is_empty() && path_is_under(dos_lower, install_root_lower) {
        return if is_non_blocking_helper_exe(dos_lower) {
            ChildProcessRole::NonBlockingTracked
        } else {
            ChildProcessRole::Blocking
        };
    }

    if game_executables.iter().any(|p| p == dos_lower) {
        return if is_non_blocking_helper_exe(dos_lower) {
            ChildProcessRole::NonBlockingTracked
        } else {
            ChildProcessRole::Blocking
        };
    }

    if is_ignored_external_exe(dos_lower) || is_windows_system_path(dos_lower) {
        return ChildProcessRole::Ignore;
    }

    if is_allowed_external_runtime_exe(dos_lower) {
        return ChildProcessRole::Blocking;
    }

    if install_root_lower.is_empty() {
        // 无安装目录元数据（如纯 PID 附加的测试场景）回退为按黑名单过滤后的默认行为
        return if is_non_blocking_helper_exe(dos_lower) {
            ChildProcessRole::NonBlockingTracked
        } else {
            ChildProcessRole::Blocking
        };
    }

    // 已知游戏安装目录的情况下，目录外的任意第三方程序（如外部聊天软件/自定义浏览器/平台更新器）不纳入守护树
    ChildProcessRole::Ignore
}

pub(super) fn is_obvious_sensor_noise(dos_lower: &str) -> bool {
    dos_lower.contains("\\windows\\")
        || dos_lower.contains("\\shadercache\\")
        || dos_lower.contains("\\gpucache\\")
        || dos_lower.contains("\\dxcache\\")
        || dos_lower.contains("\\crashpad\\")
        || dos_lower.contains("\\tencent\\wetype\\")
        || dos_lower.contains("\\data_reduction_proxy_leveldb\\")
        || dos_lower.contains("\\shared_proto_db\\")
        || dos_lower.contains("\\web applications\\")
        || dos_lower.ends_with(".log")
        || dos_lower.ends_with(".xlog")
        || dos_lower.ends_with(".etl")
}
