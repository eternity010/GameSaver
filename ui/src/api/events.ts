import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { BodyUpdateProgressEvent, CoverAssetView, DaemonStatusView } from "./types";

export const APP_EVENTS = {
  DAEMON_STATUS_CHANGED: "daemon://status-changed",
  SESSION_STARTED: "session://started",
  SESSION_HOT_SNAPSHOT: "session://hot-snapshot",
  SESSION_EXITED: "session://exited",
  RULE_SUGGESTION_READY: "rule://suggestion-ready",
  VAULT_WORKSPACE_CHANGED: "vault://workspace-changed",
  SYNC_TRANSFER_PROGRESS: "sync://transfer-progress",
  SYNC_CONFLICT_DETECTED: "sync://conflict-detected",
  SYNC_COMPLETED: "sync://completed",
  COVER_CAPTURE_READY: "cover://capture-ready",
  COVER_CAPTURE_FAILED: "cover://capture-failed",
  COVER_UPDATED: "cover://updated",
  BODY_UPDATE_PROGRESS: "library://body-update-progress",
} as const;

export interface AppEventPayloads {
  "daemon://status-changed": DaemonStatusView;
  "session://started": {
    sessionId: string;
    gameId: string;
    pid: number;
    mode: "GuardAndAdapt" | "FullLearning";
    launchedExternally?: boolean;
  };
  "session://hot-snapshot": {
    gameId: string;
    snapshotId: string;
    createdAt: number;
    storedBytes: number;
  };
  "session://exited": {
    sessionId: string;
    gameId: string;
    exitSnapshotId?: string | null;
    hadTelemetryGap?: boolean;
    exitError?: string | null;
    learningEmpty?: boolean;
    trackedPidCount?: number;
    filteredNoiseCount?: number;
  };
  "rule://suggestion-ready": {
    gameId: string;
    suggestionId: string;
    confidence: number;
    scopeCount: number;
  };
  "vault://workspace-changed": {
    gameId: string;
    headSnapshotId: string;
    activeBranch: string;
  };
  "sync://transfer-progress": {
    transferId: string;
    gameId: string;
    gameName?: string;
    remoteId?: string;
    direction: "push" | "pull";
    kind?: "save_sync" | "body_upload" | "body_install";
    phase?: string;
    stage: string;
    doneBytes: number;
    totalBytes: number;
    speedBytesPerSec?: number;
    doneFiles?: number;
    totalFiles?: number;
    percent?: number;
    status?: "running" | "done" | "error" | "cancelled" | "interrupted";
    versionId?: string | null;
    archiveReady?: boolean;
    stagingBytes?: number;
    uploadedParts?: number;
    totalParts?: number;
    errorMessage?: string | null;
    canCancel?: boolean;
    canRetry?: boolean;
    canDiscard?: boolean;
  };
  "sync://conflict-detected": {
    gameId: string;
    localBranch: string;
    conflictBranch: string;
    remoteDeviceName?: string;
  };
  "sync://completed": {
    gameId: string;
    remoteId: string;
    tipSnapshotId?: string | null;
  };
  "cover://capture-ready": {
    captureId: string;
    gameId: string;
    dataUrl: string;
    width: number;
    height: number;
  };
  "cover://capture-failed": {
    captureId: string;
    gameId: string;
    message: string;
    stillArmed?: boolean;
  };
  "cover://updated": {
    gameId: string;
    cover: CoverAssetView;
  };
  "library://body-update-progress": BodyUpdateProgressEvent;
}

export function onAppEvent<K extends keyof AppEventPayloads>(
  eventName: K,
  handler: (payload: AppEventPayloads[K]) => void,
): Promise<UnlistenFn> {
  return listen<AppEventPayloads[K]>(eventName, (event) => handler(event.payload));
}
