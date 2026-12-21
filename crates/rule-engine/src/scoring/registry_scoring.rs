use super::{CandidateVerdict, EvaluatedRegistryKey, ScoreFactor};

pub(super) fn evaluate_registry_candidate(
    template_key_path: &str,
    values: Vec<String>,
) -> EvaluatedRegistryKey {
    let mut factors = Vec::new();
    let gameplay_values: Vec<&String> = values
        .iter()
        .filter(|v| !is_display_only_reg_value(v))
        .collect();

    if gameplay_values.is_empty() {
        factors.push(ScoreFactor {
            code: "reg_display_only".to_string(),
            delta: -10,
            reason: "仅修改屏幕分辨率/窗口位置等纯显示配置键".to_string(),
        });
        return EvaluatedRegistryKey {
            template_key_path: template_key_path.to_string(),
            values,
            score: 10,
            verdict: CandidateVerdict::ConfigOnly,
            factors,
        };
    }

    let score = 60 + (gameplay_values.len().min(6) as i32) * 5;
    factors.push(ScoreFactor {
        code: "reg_gameplay_values".to_string(),
        delta: score,
        reason: format!(
            "游戏自有 HKCU 子键下写入 {} 个非显示类进度/数据键值",
            gameplay_values.len()
        ),
    });

    EvaluatedRegistryKey {
        template_key_path: template_key_path.to_string(),
        values,
        score: score.min(95),
        verdict: CandidateVerdict::ConfirmedSave,
        factors,
    }
}

fn is_display_only_reg_value(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("screenmanager ")
        || lower.starts_with("unityselectmonitor")
        || lower.starts_with("unity.cloud_userid")
        || lower.starts_with("unity.player_session")
        || lower.starts_with("unitygraphicsquality")
        || lower.contains("windowpos")
}
