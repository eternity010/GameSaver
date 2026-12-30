import type { SnapshotSummary } from "../../api/types";
import { formatUnixTime } from "../../utils/format";

export interface ResolvedDeviceOrigin {
  label: string;
  isLocal: boolean;
  fullName: string;
}

export function snapshotKindLabel(kind: SnapshotSummary["kind"]): string {
  const map: Record<string, string> = {
    exit: "退出快照",
    autosave: "局内热备",
    manual: "手动快照",
    pre_launch: "启动前保护",
    pre_restore: "恢复前保护",
    cloud_import: "云端导入",
    conflict_merge: "冲突合并",
  };
  return map[kind] ?? kind;
}

export function resolveDeviceOrigin(
  deviceId: string | null | undefined,
  localDeviceId: string | null | undefined,
  localDeviceName: string | null | undefined,
  knownDeviceNames: Record<string, string>,
): ResolvedDeviceOrigin {
  const id = (deviceId ?? "").trim();
  const localId = (localDeviceId ?? "").trim();
  const localName = (localDeviceName ?? "").trim() || "本机";

  if (!id || id === "local" || (localId && id === localId)) {
    return {
      label: localName !== "本机" ? `本机 · ${localName}` : "本机",
      isLocal: true,
      fullName: localName,
    };
  }

  const mapped = knownDeviceNames[id]?.trim();
  if (mapped) {
    return {
      label: `来自 ${mapped}`,
      isLocal: false,
      fullName: mapped,
    };
  }

  const shortId = id.slice(0, 6);
  return {
    label: `其他电脑 #${shortId}`,
    isLocal: false,
    fullName: id,
  };
}

const LEGACY_PRE_RESTORE_RE = /^pre_(restore|switch_branch)\s+before\s+([0-9a-f]{8,64})$/i;

export function formatSnapshotTitle(
  snap: SnapshotSummary,
  origin: ResolvedDeviceOrigin,
): string {
  const rawNote = snap.note?.trim();
  if (!rawNote) {
    return formatUnixTime(snap.created_at);
  }
  if (rawNote === "cloud_import") {
    return origin.isLocal ? "云端同步存档" : `${origin.label}的云端存档`;
  }
  const legacyPre = LEGACY_PRE_RESTORE_RE.exec(rawNote);
  if (legacyPre) {
    const shortHash = legacyPre[2].slice(0, 8);
    return legacyPre[1].toLowerCase() === "switch_branch"
      ? `切分支前保护快照（目标 #${shortHash}）`
      : `恢复到 #${shortHash} 前的保护快照`;
  }
  return rawNote;
}
