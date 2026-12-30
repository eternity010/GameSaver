use super::Vault;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

const DEVICE_NAMES_FILE: &str = "device-names.json";

impl Vault {
    fn device_names_path(&self) -> PathBuf {
        self.vault_root.join(DEVICE_NAMES_FILE)
    }

    fn read_device_names_unlocked(&self) -> HashMap<String, String> {
        let path = self.device_names_path();
        let Ok(raw) = fs::read_to_string(&path) else {
            return HashMap::new();
        };
        serde_json::from_str::<HashMap<String, String>>(&raw).unwrap_or_default()
    }

    /// 持久化记录设备 ID 与可读主机名映射（用于跨机时间线清晰标识每条快照来自哪台电脑）
    pub fn record_device_name(&self, device_id: &str, device_name: &str) {
        self.record_device_names([(device_id, device_name)]);
    }

    pub fn record_device_names<'a, I>(&self, entries: I)
    where
        I: IntoIterator<Item = (&'a str, &'a str)>,
    {
        let _guard = self.conn.lock().unwrap();
        let mut map = self.read_device_names_unlocked();
        let mut changed = false;
        for (id_raw, name_raw) in entries {
            let id = id_raw.trim();
            let name = name_raw.trim();
            if id.is_empty() || id == "local" || name.is_empty() {
                continue;
            }
            if map.get(id).map(String::as_str) != Some(name) {
                map.insert(id.to_string(), name.to_string());
                changed = true;
            }
        }
        if !changed {
            return;
        }
        let path = self.device_names_path();
        if let Ok(json) = serde_json::to_string_pretty(&map) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, &json).is_ok() && fs::rename(&tmp, &path).is_err() {
                let _ = fs::write(&path, &json);
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    pub fn list_device_names(&self) -> HashMap<String, String> {
        let _guard = self.conn.lock().unwrap();
        self.read_device_names_unlocked()
    }
}
