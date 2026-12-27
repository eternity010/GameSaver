<script setup lang="ts">
import { TabsContent, TabsList, TabsRoot, TabsTrigger } from "reka-ui";
import { FolderCog, GitBranch, Loader2, Shield } from "lucide-vue-next";
import { ref, watch } from "vue";
import { libraryOpenInstallDir } from "../../api/commands";
import { useLibraryStore } from "../../stores/library";
import { useToastStore } from "../../stores/toast";
import { useVaultStore } from "../../stores/vault";
import { extractErrorMessage } from "../../utils/format";
import BranchTimelineTab from "./BranchTimelineTab.vue";
import ConflictResolveDialog from "./ConflictResolveDialog.vue";
import GameEnvTab from "./GameEnvTab.vue";
import GameHero from "./GameHero.vue";
import RuleEditorDialog from "./RuleEditorDialog.vue";
import RuleMappingTab from "./RuleMappingTab.vue";
import RuleSuggestionSheet from "./RuleSuggestionSheet.vue";
import SnapshotContentDrawer from "./SnapshotContentDrawer.vue";
import SnapshotDiffDrawer from "./SnapshotDiffDrawer.vue";
import UpdateBodyDialog from "./UpdateBodyDialog.vue";
import WorkbenchBannerSlot from "./WorkbenchBannerSlot.vue";

const library = useLibraryStore();
const vault = useVaultStore();
const toast = useToastStore();

const activeTab = ref<"timeline" | "rules" | "env">("timeline");
const updateBodyOpen = ref(false);
const ruleTabRef = ref<InstanceType<typeof RuleMappingTab> | null>(null);

watch(
  () => library.selectedGameId,
  async (gameId) => {
    if (!gameId) return;
    activeTab.value = "timeline";
    try {
      await vault.loadWorkbench(gameId);
    } catch (err) {
      toast.push(`加载游戏工作台失败：${extractErrorMessage(err)}`, "error");
    }
  },
  { immediate: true },
);

function handleExportFromHero() {
  activeTab.value = "rules";
  setTimeout(() => ruleTabRef.value?.openExportYaml(), 0);
}

async function handleOpenInstallDir() {
  if (!vault.game) return;
  try {
    await libraryOpenInstallDir(vault.game.game_id);
  } catch (err) {
    toast.push(`打开游戏目录失败：${extractErrorMessage(err)}`, "error");
  }
}
</script>

<template>
  <section class="flex-1 overflow-y-auto p-6">
    <div v-if="vault.loading && !vault.game" class="flex items-center justify-center py-20 text-xs text-slate-400">
      <Loader2 :size="18" class="mr-2 animate-spin text-brand" />
      正在加载游戏存档工作台...
    </div>

    <div v-else-if="vault.game" class="mx-auto max-w-5xl space-y-4">
      <GameHero
        @export-ludusavi="handleExportFromHero"
        @open-env-tab="activeTab = 'env'"
        @open-install-dir="handleOpenInstallDir"
        @open-update-body="updateBodyOpen = true"
      />

      <WorkbenchBannerSlot @open-env-tab="activeTab = 'env'" />

      <TabsRoot v-model="activeTab" class="space-y-4">
        <TabsList class="inline-flex gap-1 rounded-lg border border-slate-800 bg-surface p-1">
          <TabsTrigger
            value="timeline"
            class="flex items-center gap-1.5 rounded-md px-3.5 py-1.5 text-xs font-medium text-slate-400 data-[state=active]:bg-elevated data-[state=active]:text-white cursor-pointer"
          >
            <GitBranch :size="13" />
            分支与时间线
          </TabsTrigger>
          <TabsTrigger
            value="rules"
            class="flex items-center gap-1.5 rounded-md px-3.5 py-1.5 text-xs font-medium text-slate-400 data-[state=active]:bg-elevated data-[state=active]:text-white cursor-pointer"
          >
            <Shield :size="13" />
            存档规则与映射
          </TabsTrigger>
          <TabsTrigger
            value="env"
            class="flex items-center gap-1.5 rounded-md px-3.5 py-1.5 text-xs font-medium text-slate-400 data-[state=active]:bg-elevated data-[state=active]:text-white cursor-pointer"
          >
            <FolderCog :size="13" />
            启动与环境
          </TabsTrigger>
        </TabsList>

        <TabsContent value="timeline">
          <BranchTimelineTab />
        </TabsContent>
        <TabsContent value="rules">
          <RuleMappingTab ref="ruleTabRef" />
        </TabsContent>
        <TabsContent value="env">
          <GameEnvTab
            @open-update-body="updateBodyOpen = true"
            @open-install-dir="handleOpenInstallDir"
          />
        </TabsContent>
      </TabsRoot>
    </div>

    <UpdateBodyDialog
      v-model:open="updateBodyOpen"
      @updated-open-env="activeTab = 'env'"
    />
    <SnapshotContentDrawer />
    <SnapshotDiffDrawer />
    <RuleSuggestionSheet />
    <RuleEditorDialog />
    <ConflictResolveDialog />
  </section>
</template>
