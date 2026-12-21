use super::{
    ConflictComparisonView, ConflictResolutionChoice, ConflictResolutionResult, SyncCoordinator,
};
use crate::error::SyncError;
use gamesaver_save_vault::ConflictMergeRequest;

impl SyncCoordinator {
    pub fn build_conflict_comparison(
        &self,
        game_id: &str,
        local_branch: &str,
        conflict_branch: &str,
    ) -> Result<ConflictComparisonView, SyncError> {
        let local_tip_id = self
            .vault
            .get_branch_tip(game_id, local_branch)?
            .ok_or_else(|| {
                SyncError::InvalidConflictState(format!("本地分支 `{local_branch}` 不存在"))
            })?;
        let remote_tip_id = self
            .vault
            .get_branch_tip(game_id, conflict_branch)?
            .ok_or_else(|| {
                SyncError::InvalidConflictState(format!("冲突分支 `{conflict_branch}` 不存在"))
            })?;

        let local_m = self.vault.get_snapshot_manifest(&local_tip_id)?;
        let remote_m = self.vault.get_snapshot_manifest(&remote_tip_id)?;
        let common_ancestor_id = self
            .vault
            .find_common_ancestor(&local_tip_id, &remote_tip_id)?;

        let (local_diff, remote_diff) = match &common_ancestor_id {
            Some(base_id) => (
                self.vault.diff_snapshots(base_id, &local_tip_id)?,
                self.vault.diff_snapshots(base_id, &remote_tip_id)?,
            ),
            None => (
                gamesaver_save_vault::compute_manifest_diff(None, &local_m),
                gamesaver_save_vault::compute_manifest_diff(None, &remote_m),
            ),
        };

        Ok(ConflictComparisonView {
            game_id: game_id.to_string(),
            local_branch: local_branch.to_string(),
            conflict_branch: conflict_branch.to_string(),
            common_ancestor_id,
            local_tip_id,
            remote_tip_id,
            local_device_id: local_m.device_id,
            remote_device_id: remote_m.device_id,
            local_updated_at: local_m.created_at,
            remote_updated_at: remote_m.created_at,
            local_diff_from_base: local_diff,
            remote_diff_from_base: remote_diff,
        })
    }

    /// 非破坏性冲突解决：无论选哪种策略，另一条线的快照都永久保留在 DAG 历史中
    pub async fn resolve_conflict(
        &self,
        game_id: &str,
        local_branch: &str,
        conflict_branch: &str,
        choice: ConflictResolutionChoice,
    ) -> Result<ConflictResolutionResult, SyncError> {
        let local_tip = self
            .vault
            .get_branch_tip(game_id, local_branch)?
            .ok_or_else(|| SyncError::InvalidConflictState(local_branch.to_string()))?;
        let remote_tip = self
            .vault
            .get_branch_tip(game_id, conflict_branch)?
            .ok_or_else(|| SyncError::InvalidConflictState(conflict_branch.to_string()))?;

        match choice.clone() {
            ConflictResolutionChoice::KeepLocalAndSupersede => {
                let merged = self
                    .vault
                    .commit_conflict_merge_snapshot(ConflictMergeRequest {
                        game_id: game_id.to_string(),
                        branch_name: local_branch.to_string(),
                        parent_id: local_tip.clone(),
                        second_parent_id: remote_tip.clone(),
                        content_source_snapshot_id: local_tip.clone(),
                        device_id: self.device.device_id.clone(),
                        note: Some(format!("解决冲突：保留本机并合并 {conflict_branch} 血缘")),
                    })?;
                let remote_manifests = self.list_remote_manifest_ids(game_id).await?;
                let to_push = self.collect_unpushed_chain(&merged.snapshot_id, &remote_manifests)?;
                let push_list = if to_push.is_empty() {
                    vec![merged.snapshot_id.clone()]
                } else {
                    to_push
                };
                let _ = self
                    .push_incremental(game_id, local_branch, &merged.snapshot_id, &push_list)
                    .await?;
                // 仅在远端推送完整父链成功后才删除冲突分支，断网时仍保留现场可重试
                self.vault.delete_branch(game_id, conflict_branch)?;
                Ok(ConflictResolutionResult {
                    choice,
                    merged_snapshot_id: Some(merged.snapshot_id),
                    restore_report: None,
                })
            }
            ConflictResolutionChoice::AdoptRemoteAndSupersede => {
                let mut cas_pin = self.vault.begin_cas_import_pin();
                let _ = self
                    .ensure_snapshot_objects_local(game_id, &remote_tip, &mut cas_pin)
                    .await?;
                let restore = self.vault.restore_snapshot(game_id, &remote_tip)?;
                drop(cas_pin);
                let merged = self
                    .vault
                    .commit_conflict_merge_snapshot(ConflictMergeRequest {
                        game_id: game_id.to_string(),
                        branch_name: local_branch.to_string(),
                        parent_id: local_tip.clone(),
                        second_parent_id: remote_tip.clone(),
                        content_source_snapshot_id: remote_tip.clone(),
                        device_id: self.device.device_id.clone(),
                        note: Some(format!("解决冲突：采纳远端 {conflict_branch} 并合并血缘")),
                    })?;
                let remote_manifests = self.list_remote_manifest_ids(game_id).await?;
                let to_push = self.collect_unpushed_chain(&merged.snapshot_id, &remote_manifests)?;
                let push_list = if to_push.is_empty() {
                    vec![merged.snapshot_id.clone()]
                } else {
                    to_push
                };
                let _ = self
                    .push_incremental(game_id, local_branch, &merged.snapshot_id, &push_list)
                    .await?;
                self.vault.delete_branch(game_id, conflict_branch)?;
                Ok(ConflictResolutionResult {
                    choice,
                    merged_snapshot_id: Some(merged.snapshot_id),
                    restore_report: Some(restore),
                })
            }
            ConflictResolutionChoice::SplitIntoIndependentBranch { new_branch_name } => {
                // 1. 将远端分叉内容独立保全为新分支并写入其远端 ref
                self.vault
                    .rename_branch(game_id, conflict_branch, &new_branch_name, true)?;
                self.write_local_device_ref(game_id, &new_branch_name, &remote_tip)
                    .await?;
                // 2. 在原分支上记录非破坏性收敛提交（内容保持本机，双亲纳入 remote_tip），彻底消除下次同步死循环分叉
                let converged = self
                    .vault
                    .commit_conflict_merge_snapshot(ConflictMergeRequest {
                        game_id: game_id.to_string(),
                        branch_name: local_branch.to_string(),
                        parent_id: local_tip.clone(),
                        second_parent_id: remote_tip.clone(),
                        content_source_snapshot_id: local_tip.clone(),
                        device_id: self.device.device_id.clone(),
                        note: Some(format!(
                            "解决冲突：远端进度拆出为独立分支 `{new_branch_name}` 并收敛原分支"
                        )),
                    })?;
                let remote_manifests = self.list_remote_manifest_ids(game_id).await?;
                let to_push =
                    self.collect_unpushed_chain(&converged.snapshot_id, &remote_manifests)?;
                let push_list = if to_push.is_empty() {
                    vec![converged.snapshot_id.clone()]
                } else {
                    to_push
                };
                let _ = self
                    .push_incremental(game_id, local_branch, &converged.snapshot_id, &push_list)
                    .await?;
                Ok(ConflictResolutionResult {
                    choice: ConflictResolutionChoice::SplitIntoIndependentBranch { new_branch_name },
                    merged_snapshot_id: Some(converged.snapshot_id),
                    restore_report: None,
                })
            }
        }
    }

}
