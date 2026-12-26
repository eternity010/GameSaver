use super::{CandidateVerdict, EvaluatedRegistryKey, ScoreFactor};

const RUNTIME_NOISE_REGISTRY_PREFIXES: &[&str] = &[
    "software\\nwjs",
    "software\\chromium",
    "software\\google\\chrome",
    "software\\google\\update",
    "software\\electron",
    "software\\mozilla",
    "software\\valve\\steam",
    "software\\epicgames",
    "software\\nvidia corporation",
    "software\\amd",
    "software\\ati",
    "software\\intel",
    "software\\khronos",
    "software\\tencent\\wetype",
    "software\\sogouinput",
    "software\\baidu",
    "software\\classes",
    "software\\policies",
    "control panel",
    "environment",
    "keyboard layout",
    "volatile environment",
];

pub(super) fn evaluate_registry_candidate(
    template_key_path: &str,
    values: Vec<String>,
) -> EvaluatedRegistryKey {
    let mut factors = Vec::new();
    if is_system_or_runtime_registry_noise(template_key_path) {
        factors.push(ScoreFactor {
            code: "reg_runtime_noise_veto".to_string(),
            delta: -100,
            reason: "命中系统组件/浏览器外壳/显卡驱动/输入法运行时注册表键，直接过滤".to_string(),
        });
        return EvaluatedRegistryKey {
            template_key_path: template_key_path.to_string(),
            values,
            score: -100,
            verdict: CandidateVerdict::Noise,
            factors,
        };
    }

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

fn is_system_or_runtime_registry_noise(template_key_path: &str) -> bool {
    let norm = template_key_path
        .trim()
        .replace('/', "\\")
        .to_ascii_lowercase();
    let subkey = norm
        .strip_prefix("<hkcu>\\")
        .or_else(|| norm.strip_prefix("hkcu\\"))
        .unwrap_or(&norm);

    // 过滤全部 Windows / Office / Edge / Spelling 等 Microsoft 系统组件键（放行 Microsoft Games）
    if (subkey == "software\\microsoft" || subkey.starts_with("software\\microsoft\\"))
        && !subkey.starts_with("software\\microsoft\\microsoft games")
        && !subkey.starts_with("software\\microsoft\\games")
    {
        return true;
    }

    RUNTIME_NOISE_REGISTRY_PREFIXES
        .iter()
        .any(|p| subkey == *p || subkey.starts_with(&format!("{p}\\")))
}

fn is_display_only_reg_value(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("screenmanager ")
        || lower.starts_with("unityselectmonitor")
        || lower.starts_with("unity.cloud_userid")
        || lower.starts_with("unity.player_session")
        || lower.starts_with("unity_connect.")
        || lower.starts_with("unitygraphicsquality")
        || lower.contains("windowpos")
}
