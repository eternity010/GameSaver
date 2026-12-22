use gamesaver_ipc_proto::SessionCaptureMode;
use gamesaver_rule_engine::ScoredRuleProposal;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCandidateDigest {
    pub path: String,
    pub score: i32,
    pub verdict: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionExitDiagnostics {
    pub mode: SessionCaptureMode,
    pub duration_ms: i64,
    pub tracked_pid_count: usize,
    pub raw_file_events: usize,
    pub raw_registry_events: usize,
    pub suggested_scopes: usize,
    pub filtered_noise_count: usize,
    pub top_candidates: Vec<SessionCandidateDigest>,
}

impl SessionExitDiagnostics {
    pub fn from_proposal(
        mode: SessionCaptureMode,
        duration_ms: i64,
        tracked_pid_count: usize,
        raw_file_events: usize,
        raw_registry_events: usize,
        proposal: Option<&ScoredRuleProposal>,
    ) -> Self {
        let mut top_candidates = Vec::new();
        let (suggested_scopes, filtered_noise_count) = match proposal {
            Some(p) => {
                let mut evals: Vec<(&str, i32, String)> = p
                    .file_evaluations
                    .iter()
                    .map(|e| {
                        (
                            e.template_path.as_str(),
                            e.score,
                            format!("{:?}", e.verdict),
                        )
                    })
                    .chain(p.registry_evaluations.iter().map(|r| {
                        (
                            r.template_key_path.as_str(),
                            r.score,
                            format!("{:?}", r.verdict),
                        )
                    }))
                    .collect();
                evals.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
                for (path, score, verdict) in evals.into_iter().take(8) {
                    top_candidates.push(SessionCandidateDigest {
                        path: path.to_string(),
                        score,
                        verdict,
                    });
                }
                (p.suggested_rule.scopes.len(), p.filtered_noise_count)
            }
            None => (0, 0),
        };

        Self {
            mode,
            duration_ms: duration_ms.max(0),
            tracked_pid_count,
            raw_file_events,
            raw_registry_events,
            suggested_scopes,
            filtered_noise_count,
            top_candidates,
        }
    }
}
