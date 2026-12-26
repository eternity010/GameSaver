use super::{DagRelation, RemoteBranchRef, SyncCoordinator};
use crate::error::SyncError;
use std::collections::{HashSet, VecDeque};

impl SyncCoordinator {
    pub(super) fn is_ancestor_with_refs(
        &self,
        ancestor: &str,
        descendant: &str,
        remote_refs: &[RemoteBranchRef],
    ) -> Result<bool, SyncError> {
        if ancestor == descendant || self.vault.is_ancestor(ancestor, descendant)? {
            return Ok(true);
        }
        // 当发送端中段 autosave 曾被剪枝时，借助 .ref 附带的 recent_ancestors 仍可精确识别祖先关系
        Ok(remote_refs.iter().any(|r| {
            r.tip_snapshot_id == descendant && r.recent_ancestors.iter().any(|a| a == ancestor)
        }))
    }

    pub(super) fn compute_dag_relation(
        &self,
        local_tip: Option<&str>,
        remote_refs: &[RemoteBranchRef],
    ) -> Result<DagRelation, SyncError> {
        let self_remote_ref = remote_refs
            .iter()
            .find(|r| r.device_id == self.device.device_id);
        let other_device_refs: Vec<&RemoteBranchRef> = remote_refs
            .iter()
            .filter(|r| r.device_id != self.device.device_id)
            .collect();

        // 单机模式（远端无其他设备 ref）：本机只可能与自身旧 ref 构成 UpToDate / Behind / Ahead，绝不可自冲突
        if other_device_refs.is_empty() {
            return match (local_tip, self_remote_ref) {
                (None, None) => Ok(DagRelation::UpToDate),
                (None, Some(sr)) => Ok(DagRelation::Behind {
                    target_tip: sr.tip_snapshot_id.clone(),
                    from_device: sr.device_name.clone(),
                }),
                (Some(lt), Some(sr)) if sr.tip_snapshot_id == lt => Ok(DagRelation::UpToDate),
                (Some(lt), Some(sr))
                    if self.is_ancestor_with_refs(lt, &sr.tip_snapshot_id, remote_refs)? =>
                {
                    Ok(DagRelation::Behind {
                        target_tip: sr.tip_snapshot_id.clone(),
                        from_device: sr.device_name.clone(),
                    })
                }
                (Some(lt), _) => {
                    let remote_known: HashSet<String> = self_remote_ref
                        .map(|r| r.tip_snapshot_id.clone())
                        .into_iter()
                        .collect();
                    let missing = self.collect_unpushed_chain(lt, &remote_known)?;
                    Ok(DagRelation::Ahead {
                        missing_remote_snapshots: missing,
                    })
                }
            };
        }

        // 多机模式：前沿比较只纳入本机 local_tip 与其他设备的 remote refs（剔除本机陈旧 ref 防止伪自冲突）
        let mut all_tips: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        if let Some(lt) = local_tip {
            if seen.insert(lt.to_string()) {
                all_tips.push(lt.to_string());
            }
        }
        for r in &other_device_refs {
            if seen.insert(r.tip_snapshot_id.clone()) {
                all_tips.push(r.tip_snapshot_id.clone());
            }
        }

        if all_tips.is_empty() {
            return Ok(DagRelation::UpToDate);
        }

        // 计算活跃前沿集合 Frontier：剔除任何是集合中其他节点严格祖先的旧指针
        let mut frontier: Vec<String> = Vec::new();
        for cand in &all_tips {
            let mut is_strict_ancestor_of_other = false;
            for other in &all_tips {
                if cand != other && self.is_ancestor_with_refs(cand, other, remote_refs)? {
                    is_strict_ancestor_of_other = true;
                    break;
                }
            }
            if !is_strict_ancestor_of_other {
                frontier.push(cand.clone());
            }
        }

        if frontier.len() == 1 {
            let winner = &frontier[0];
            if local_tip == Some(winner.as_str()) {
                if self_remote_ref
                    .map(|r| r.tip_snapshot_id == *winner)
                    .unwrap_or(false)
                {
                    return Ok(DagRelation::UpToDate);
                }
                let remote_known: HashSet<String> = remote_refs
                    .iter()
                    .map(|r| r.tip_snapshot_id.clone())
                    .collect();
                let missing = self.collect_unpushed_chain(winner, &remote_known)?;
                return Ok(DagRelation::Ahead {
                    missing_remote_snapshots: missing,
                });
            }
            let from_device = other_device_refs
                .iter()
                .find(|r| r.tip_snapshot_id == *winner)
                .map(|r| r.device_name.clone())
                .unwrap_or_else(|| "remote".to_string());
            return Ok(DagRelation::Behind {
                target_tip: winner.clone(),
                from_device,
            });
        }

        // |Frontier| >= 2 -> 真多机分叉冲突！
        let local_id = local_tip
            .map(ToString::to_string)
            .unwrap_or_else(|| frontier[0].clone());
        let remote_frontier_refs: Vec<RemoteBranchRef> = other_device_refs
            .into_iter()
            .filter(|r| frontier.contains(&r.tip_snapshot_id) && r.tip_snapshot_id != local_id)
            .cloned()
            .collect();
        let common_ancestor = if let Some(first_remote) = remote_frontier_refs.first() {
            self.vault
                .find_common_ancestor(&local_id, &first_remote.tip_snapshot_id)?
        } else {
            None
        };

        Ok(DagRelation::Diverged {
            local_tip: local_id,
            remote_tips: remote_frontier_refs,
            common_ancestor,
        })
    }

    /// 收集从 `tip` 往上直到遇到已存在于 `stop_set` 的全部本地提交（优先走 SQLite 桥接后的父链）
    pub(super) fn collect_unpushed_chain(
        &self,
        tip_id: &str,
        stop_set: &HashSet<String>,
    ) -> Result<Vec<String>, SyncError> {
        let mut chain = Vec::new();
        let mut visited = HashSet::new();
        let mut queue = VecDeque::from([tip_id.to_string()]);
        while let Some(curr) = queue.pop_front() {
            if !visited.insert(curr.clone()) || stop_set.contains(&curr) {
                continue;
            }
            let (p1, p2) = self.vault.get_snapshot_parents(&curr)?;
            if let Some(p1) = p1 {
                if !stop_set.contains(&p1) && self.vault.has_snapshot(&p1)? {
                    queue.push_back(p1);
                }
            }
            if let Some(p2) = p2 {
                if !stop_set.contains(&p2) && self.vault.has_snapshot(&p2)? {
                    queue.push_back(p2);
                }
            }
            chain.push(curr);
        }
        chain.reverse();
        Ok(chain)
    }
}
