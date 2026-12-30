import { defineStore } from "pinia";
import { ref } from "vue";
import { settingsGet, settingsUpdate } from "../api/commands";
import type { AppSettings, ManifestInfoView } from "../api/types";

export const useSettingsStore = defineStore("settings", () => {
  const settings = ref<AppSettings>({
    hotSnapshotEnabled: true,
    hotSnapshotCooldownSec: 60,
    autoSyncOnExit: true,
    autoSyncBeforeLaunch: true,
    retentionPolicy: {
      keep_versions_per_branch: 20,
      keep_autosaves_per_game: 2,
    },
    bodyArchiveExtensionEnabled: true,
    managedLibraryRoot: null,
    customEnginePluginsDir: null,
    deviceId: "local",
    deviceName: "Local-PC",
  });
  const manifestInfo = ref<ManifestInfoView | null>(null);

  async function load() {
    const [loaded, manifest] = await settingsGet();
    settings.value = loaded;
    manifestInfo.value = manifest;
  }

  async function update(patch: Partial<AppSettings>) {
    const next: AppSettings = { ...settings.value, ...patch };
    settings.value = await settingsUpdate(next);
    return settings.value;
  }

  return {
    settings,
    manifestInfo,
    load,
    update,
  };
});
