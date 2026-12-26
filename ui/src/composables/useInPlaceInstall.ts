import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { ref } from "vue";
import { bodyExtInstall, bodyExtListRemote } from "../api/commands";
import { useBodyStore } from "../stores/bodyStore";
import { useLibraryStore } from "../stores/library";
import { useSettingsStore } from "../stores/settings";
import { useSyncStore } from "../stores/sync";
import { useToastStore } from "../stores/toast";
import { useVaultStore } from "../stores/vault";
import { extractErrorMessage } from "../utils/format";

export function useInPlaceInstall() {
  const bodyStore = useBodyStore();
  const library = useLibraryStore();
  const settings = useSettingsStore();
  const sync = useSyncStore();
  const toast = useToastStore();
  const vault = useVaultStore();

  const installing = ref(false);
  const locating = ref(false);

  async function installCloudBody(
    gameId: string,
    opts?: { versionId?: string; customTargetDir?: string | null },
  ) {
    const remote = sync.primaryRemote;
    if (!remote) {
      toast.push("请先在「云同步」配置并连接云端远端", "warn");
      library.setView("sync");
      return false;
    }

    let versionId = opts?.versionId?.trim() || "";
    if (!versionId) {
      const card = bodyStore.cardForGame(remote.remoteId, gameId);
      versionId = card?.latestVersionId || card?.versions[0]?.version_id || "";
    }
    if (!versionId) {
      try {
        const versions = await bodyExtListRemote(remote.remoteId, gameId);
        versionId = versions[0]?.version_id ?? "";
      } catch (err) {
        toast.push(`读取云端本体版本失败：${extractErrorMessage(err)}`, "error");
        return false;
      }
    }
    if (!versionId) {
      toast.push("云端尚未找到该游戏的纯净本体包，请先在源设备上传纯净本体", "warn");
      return false;
    }

    const customDir = opts?.customTargetDir?.trim() || null;
    if (!customDir && !settings.settings.managedLibraryRoot?.trim()) {
      try {
        const picked = await openDialog({
          directory: true,
          multiple: false,
          title: "首次安装：选择统一单机游戏库根目录（用于存放下载的游戏本体）",
        });
        if (typeof picked !== "string" || !picked.trim()) {
          return false;
        }
        await settings.update({
          managedLibraryRoot: picked.trim(),
        });
      } catch (err) {
        toast.push(`选择安装目录失败：${extractErrorMessage(err)}`, "error");
        return false;
      }
    }

    installing.value = true;
    try {
      const res = await bodyExtInstall(remote.remoteId, gameId, versionId, customDir);
      await library.loadGames();
      void library.loadCover(gameId, true);
      if (vault.loadedGameId === gameId) {
        await vault.loadWorkbench(gameId);
      }
      const extras: string[] = [];
      if (res.ruleImported) extras.push("已导入云端存档规则");
      if (res.savesRestored) extras.push("已自动恢复最新存档");
      if (res.safetySnapshotId) extras.push("已先留存替换前安全快照");
      const suffix = extras.length ? `（${extras.join("、")}）` : "";
      toast.push(
        `安装完成：已校验写入 ${res.install.extracted_files} 个本体文件${suffix}`,
        "success",
        5000,
      );
      return true;
    } catch (err) {
      toast.push(`下载安装失败：${extractErrorMessage(err)}`, "error", 5500);
      return false;
    } finally {
      installing.value = false;
    }
  }

  async function locateLocalExecutable(gameId: string, displayName: string) {
    locating.value = true;
    try {
      const picked = await openDialog({
        directory: false,
        multiple: false,
        title: `为「${displayName}」选择本机启动程序 (.exe)`,
        filters: [{ name: "游戏可执行文件", extensions: ["exe"] }],
      });
      if (typeof picked !== "string" || !picked.trim()) return false;

      const remote = sync.primaryRemote;
      if (remote) {
        const rep = await sync.bindRemoteGame(remote.remoteId, gameId, {
          localTargetPath: picked.trim(),
          applyRule: true,
          restoreSaves: true,
        });
        await library.loadGames();
        if (vault.loadedGameId === gameId) await vault.loadWorkbench(gameId);
        const parts: string[] = ["已定位本机目录"];
        if (rep.ruleApplied) parts.push("已同步存档规则");
        if (rep.savesRestored) parts.push("已恢复云端存档");
        toast.push(`${displayName}：${parts.join("，")}`, "success");
      } else {
        await library.rebindInstallRoot(gameId, picked.trim());
        if (vault.loadedGameId === gameId) await vault.loadWorkbench(gameId);
        toast.push(`${displayName}：已更新安装目录`, "success");
      }
      return true;
    } catch (err) {
      toast.push(`定位本机目录失败：${extractErrorMessage(err)}`, "error");
      return false;
    } finally {
      locating.value = false;
    }
  }

  return {
    installing,
    locating,
    installCloudBody,
    locateLocalExecutable,
  };
}
