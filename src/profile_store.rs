//! Local JSON persistence for settings and manually managed venue profiles.
//!
//! * Files live under `%LOCALAPPDATA%\DisplayStretch` by default.
//! * Reads never modify a file. A corrupt file yields defaults plus readable
//!   warnings and remains byte-for-byte intact on disk.
//! * The first save that would replace a corrupt file first archives the
//!   original as `*.invalid-<timestamp>.json`.
//! * Writes go through a temporary sibling file and a rename, so a crash never
//!   leaves a half-written JSON document.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;

use crate::calibration::Calibration;
use crate::model::{
    APP_NAME, AppSettings, HotkeySettings, MonitorKey, Profile, ProfileFile,
    SETTINGS_SCHEMA_VERSION, SourceChoice, VirtualDisplayPrefs, unix_millis,
};

#[derive(Clone, Debug)]
pub struct StorePaths {
    pub root: PathBuf,
    pub settings: PathBuf,
    pub profiles: PathBuf,
    pub logs: PathBuf,
}

impl StorePaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            settings: root.join("settings.json"),
            profiles: root.join("profiles.json"),
            logs: root.join("logs"),
            root,
        }
    }

    /// Data directory resolution. `DISPLAYSTRETCH_DATA_DIR` is honored for
    /// isolated tests and portable launches; otherwise LocalAppData is used.
    pub fn discover() -> Self {
        if let Some(dir) = std::env::var_os("DISPLAYSTRETCH_DATA_DIR") {
            if !dir.is_empty() {
                return Self::new(PathBuf::from(dir));
            }
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            if !local.is_empty() {
                return Self::new(PathBuf::from(local).join(APP_NAME));
            }
        }
        Self::new(
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(".displaystretch-local"),
        )
    }

    pub fn ensure_root(&self) -> Result<()> {
        fs::create_dir_all(&self.root)
            .with_context(|| format!("无法创建配置目录 {}", self.root.display()))?;
        fs::create_dir_all(&self.logs)
            .with_context(|| format!("无法创建日志目录 {}", self.logs.display()))?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct LoadOutcome<T> {
    pub value: T,
    pub warnings: Vec<String>,
    pub existed: bool,
    pub parse_failed: bool,
    pub missing_fields: bool,
    pub sanitized: bool,
}

impl<T> LoadOutcome<T> {
    pub fn has_warnings(&self) -> bool {
        !self.warnings.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Low-level helpers
// ---------------------------------------------------------------------------

fn read_value(path: &Path) -> std::result::Result<Option<Value>, String> {
    match fs::read_to_string(path) {
        Ok(text) => {
            if text.trim().is_empty() {
                return Err("文件为空".into());
            }
            serde_json::from_str::<Value>(&text).map(Some).map_err(|e| {
                format!(
                    "JSON 解析失败（第 {} 行，第 {} 列）：{e}",
                    e.line(),
                    e.column()
                )
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("无法读取文件：{error}")),
    }
}

fn missing_keys(value: &Value, keys: &[&str], prefix: &str) -> Vec<String> {
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    keys.iter()
        .filter(|key| !object.contains_key(**key))
        .map(|key| format!("缺少字段 `{prefix}{key}`，已使用默认值"))
        .collect()
}

fn missing_calibration_keys(value: &Value, prefix: &str) -> Vec<String> {
    // Calibration has #[serde(default)]: a missing nested object is itself a
    // missing-field warning, while individual missing keys get named.
    let Some(cal) = value.get("calibration") else {
        return vec![format!("缺少字段 `{prefix}calibration`，已使用默认校准")];
    };
    missing_keys(
        cal,
        &[
            "left",
            "right",
            "top",
            "bottom",
            "reference_aspect",
            "rotation",
            "perspective_enabled",
            "quad",
        ],
        &format!("{prefix}calibration."),
    )
}

fn is_valid_json_file(path: &Path) -> bool {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str::<Value>(&text).is_ok(),
        Err(_) => true, // missing/unreadable -> nothing to archive
    }
}

/// Preserve a corrupt file before replacing it. Never deletes the original
/// bytes; it just keeps an additional archived copy under a new name.
fn archive_if_corrupt(path: &Path) -> Result<()> {
    if !path.exists() || is_valid_json_file(path) {
        return Ok(());
    }
    let stamp = unix_millis();
    let mut archive = path.as_os_str().to_os_string();
    archive.push(format!(".invalid-{stamp}.json"));
    let archive = PathBuf::from(archive);
    let bytes = fs::read(path).with_context(|| format!("无法读取损坏文件 {}", path.display()))?;
    fs::write(&archive, &bytes)
        .with_context(|| format!("无法归档损坏文件到 {}", archive.display()))?;
    Ok(())
}

/// Atomic-ish UTF-8 JSON write: sibling temp file, flush + sync, then rename.
pub fn write_json_atomic<T: Serialize>(
    path: &Path,
    value: &T,
    archive_corrupt: bool,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("无法创建目录 {}", parent.display()))?;
    }
    if archive_corrupt {
        archive_if_corrupt(path)?;
    }
    let text = serde_json::to_string_pretty(value).context("无法序列化 JSON")?;
    let temp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    {
        let mut file = fs::File::create(&temp)
            .with_context(|| format!("无法创建临时文件 {}", temp.display()))?;
        file.write_all(text.as_bytes())
            .with_context(|| format!("无法写入临时文件 {}", temp.display()))?;
        file.write_all(b"\n")?;
        file.sync_all().ok();
    }
    if let Err(first_error) = fs::rename(&temp, path) {
        // On some Windows filesystems a rename over an existing read-only or
        // concurrently scanned file can fail. Retry once via ReplaceFileW is
        // intentionally not used here; surface the error and keep the original.
        let _ = fs::remove_file(&temp);
        return Err(first_error).with_context(|| format!("无法替换 {}", path.display()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// Load app settings. Corrupt files never throw and never get overwritten.
pub fn load_settings(path: &Path) -> LoadOutcome<AppSettings> {
    let mut warnings = Vec::new();
    match read_value(path) {
        Ok(None) => LoadOutcome {
            value: AppSettings::default(),
            // A fresh installation has no settings file yet; that is normal
            // and should not look like an error in the first-run UI.
            warnings: Vec::new(),
            existed: false,
            parse_failed: false,
            missing_fields: false,
            sanitized: false,
        },
        Ok(Some(value)) => {
            let mut missing = Vec::new();
            missing.extend(missing_keys(
                &value,
                &[
                    "schema_version",
                    "calibration",
                    "mode",
                    "capture_filter",
                    "hdr_enabled",
                    "virtual_display",
                    "theme",
                    "target",
                    "source",
                    "selected_profile",
                    "hotkeys",
                ],
                "",
            ));
            missing.extend(missing_calibration_keys(&value, ""));
            if let Some(vdd) = value.get("virtual_display") {
                missing.extend(missing_keys(
                    vdd,
                    &[
                        "a3_width",
                        "a3_height",
                        "b_auto",
                        "b_width",
                        "b_height",
                        "refresh_hz",
                        "disable_on_exit",
                    ],
                    "virtual_display.",
                ));
            }
            if let Some(hotkeys) = value.get("hotkeys") {
                missing.extend(missing_keys(
                    hotkeys,
                    &[
                        "emergency",
                        "toggle_output",
                        "toggle_mode_ab",
                        "enter_calibration",
                    ],
                    "hotkeys.",
                ));
            }
            let missing_fields = !missing.is_empty();
            if missing_fields {
                warnings.extend(missing);
            }
            let mut settings = match serde_json::from_value::<AppSettings>(value) {
                Ok(settings) => settings,
                Err(error) => {
                    warnings.push(format!(
                        "设置文件解析失败（{error}）。当前使用默认值；原文件保持不变。"
                    ));
                    return LoadOutcome {
                        value: AppSettings::default(),
                        warnings,
                        existed: true,
                        parse_failed: true,
                        missing_fields,
                        sanitized: false,
                    };
                }
            };
            let before = settings.clone();
            settings.sanitize();
            let sanitized = before != settings;
            if sanitized {
                warnings.push("部分数值超出安全范围，已在内存中钳制；磁盘文件未修改。".into());
            }
            if settings.schema_version != SETTINGS_SCHEMA_VERSION {
                warnings.push(format!(
                    "设置文件版本为 {}，当前程序版本为 {}，已按兼容方式读取。",
                    before.schema_version, SETTINGS_SCHEMA_VERSION
                ));
                settings.schema_version = SETTINGS_SCHEMA_VERSION;
            }
            LoadOutcome {
                value: settings,
                warnings,
                existed: true,
                parse_failed: false,
                missing_fields,
                sanitized,
            }
        }
        Err(error) => {
            warnings.push(format!(
                "设置文件解析失败（{error}）。当前使用默认值；原文件保持不变。"
            ));
            LoadOutcome {
                value: AppSettings::default(),
                warnings,
                existed: true,
                parse_failed: true,
                missing_fields: false,
                sanitized: false,
            }
        }
    }
}

/// Save settings. A corrupt original is archived before being replaced.
pub fn save_settings(path: &Path, settings: &AppSettings) -> Result<()> {
    write_json_atomic(path, settings, true)
}

/// Export settings to an explicit user-chosen path (used by tests/CLI and
/// future backup commands). Explicit exports replace same-named exports.
pub fn export_settings(path: &Path, settings: &AppSettings) -> Result<()> {
    write_json_atomic(path, settings, true)
}

// ---------------------------------------------------------------------------
// Profiles
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct ProfileStore {
    pub profiles: Vec<Profile>,
}

impl ProfileStore {
    pub const MAX_PROFILES: usize = 128;

    pub fn get(&self, name: &str) -> Option<&Profile> {
        self.profiles
            .iter()
            .find(|profile| profile.name.eq_ignore_ascii_case(name.trim()))
    }

    pub fn names(&self) -> Vec<String> {
        self.profiles.iter().map(|p| p.name.clone()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    /// Save or replace by case-insensitive name. Empty or control-character
    /// names are rejected; whitespace is trimmed and length capped at 64 chars.
    pub fn upsert(&mut self, mut profile: Profile) -> Result<()> {
        profile.name = normalize_profile_name(&profile.name)?;
        profile.sanitize();
        if let Some(index) = self
            .profiles
            .iter()
            .position(|existing| existing.name.eq_ignore_ascii_case(&profile.name))
        {
            profile.name = self.profiles[index].name.clone();
            self.profiles[index] = profile;
            return Ok(());
        }
        if self.profiles.len() >= Self::MAX_PROFILES {
            bail!("场地配置数量已达上限（{} 个）", Self::MAX_PROFILES);
        }
        self.profiles.push(profile);
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.profiles.len();
        self.profiles
            .retain(|profile| !profile.name.eq_ignore_ascii_case(name));
        self.profiles.len() != before
    }

    /// Merge profiles from an import document. Name collisions never overwrite
    /// existing manual profiles; imported entries get a numbered suffix.
    pub fn merge_imported(&mut self, imported: Vec<Profile>) -> (usize, Vec<String>) {
        let mut added = 0;
        let mut warnings = Vec::new();
        for mut profile in imported {
            if self.profiles.len() >= Self::MAX_PROFILES {
                warnings.push(format!(
                    "已达到 {} 个配置的上限，其余导入项被忽略。",
                    Self::MAX_PROFILES
                ));
                break;
            }
            let original = if profile.name.trim().is_empty() {
                "未命名场地".to_string()
            } else {
                profile.name.trim().to_string()
            };
            let mut candidate = original.clone();
            let mut suffix = 1;
            while self
                .profiles
                .iter()
                .any(|existing| existing.name.eq_ignore_ascii_case(&candidate))
            {
                candidate = format!("{original} (导入 {suffix})");
                suffix += 1;
            }
            profile.name = candidate.chars().take(64).collect();
            profile.sanitize();
            self.profiles.push(profile);
            added += 1;
        }
        (added, warnings)
    }
}

pub fn normalize_profile_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        bail!("场地配置名称不能为空");
    }
    if trimmed.chars().any(|c| c.is_control()) {
        bail!("场地配置名称不能包含控制字符");
    }
    let normalized: String = trimmed.chars().take(64).collect();
    if normalized.is_empty() {
        bail!("场地配置名称不能为空");
    }
    Ok(normalized)
}

/// Load manually managed profiles. A corrupt file falls back to an empty store
/// with warnings; the file is never rewritten by this function.
pub fn load_profiles(path: &Path) -> LoadOutcome<ProfileStore> {
    let mut warnings = Vec::new();
    match read_value(path) {
        Ok(None) => LoadOutcome {
            value: ProfileStore::default(),
            warnings,
            existed: false,
            parse_failed: false,
            missing_fields: false,
            sanitized: false,
        },
        Ok(Some(value)) => {
            let mut missing_fields = false;
            let profiles_value = if value.is_array() {
                value.clone()
            } else {
                let missing = missing_keys(&value, &["profiles"], "");
                missing_fields = !missing.is_empty();
                warnings.extend(missing);
                match value.get("profiles") {
                    Some(profiles) => profiles.clone(),
                    None => {
                        warnings.push(
                            "配置文件缺少 `profiles` 数组，已回退为空列表；原文件保持不变。".into(),
                        );
                        return LoadOutcome {
                            value: ProfileStore::default(),
                            warnings,
                            existed: true,
                            parse_failed: true,
                            missing_fields,
                            sanitized: false,
                        };
                    }
                }
            };
            let parsed = if profiles_value.is_array() {
                serde_json::from_value::<Vec<Profile>>(profiles_value)
            } else {
                serde_json::from_value::<Vec<Profile>>(profiles_value.clone())
            };
            let mut raw_profiles = match parsed {
                Ok(profiles) => profiles,
                Err(error) => {
                    warnings.push(format!(
                        "场地配置文件解析失败（{error}）。已回退为空列表；原文件保持不变。"
                    ));
                    return LoadOutcome {
                        value: ProfileStore::default(),
                        warnings,
                        existed: true,
                        parse_failed: true,
                        missing_fields,
                        sanitized: false,
                    };
                }
            };
            let original = raw_profiles.clone();
            let mut store = ProfileStore::default();
            for (index, mut profile) in raw_profiles.drain(..).enumerate() {
                if profile.name.trim().is_empty() {
                    profile.name = format!("未命名场地 {}", index + 1);
                    warnings.push(format!(
                        "第 {} 个配置缺少名称，已命名为 `{}`。",
                        index + 1,
                        profile.name
                    ));
                }
                profile.sanitize();
                if let Err(error) = store.upsert(profile) {
                    warnings.push(format!("第 {} 个配置被忽略：{error}", index + 1));
                }
            }
            let sanitized = original != store.profiles;
            if sanitized {
                warnings.push("部分场地配置数值已钳制或名称已规范化（仅在内存中）。".into());
            }
            LoadOutcome {
                value: store,
                warnings,
                existed: true,
                parse_failed: false,
                missing_fields,
                sanitized,
            }
        }
        Err(error) => {
            warnings.push(format!(
                "场地配置文件解析失败（{error}）。已回退为空列表；原文件保持不变。"
            ));
            LoadOutcome {
                value: ProfileStore::default(),
                warnings,
                existed: true,
                parse_failed: true,
                missing_fields: false,
                sanitized: false,
            }
        }
    }
}

pub fn save_profiles(path: &Path, store: &ProfileStore) -> Result<()> {
    let file = ProfileFile {
        schema_version: SETTINGS_SCHEMA_VERSION,
        exported_by: APP_NAME.into(),
        profiles: store.profiles.clone(),
    };
    write_json_atomic(path, &file, true)
}

/// Export profiles to a user-chosen path. This is an explicit overwrite of
/// that export target, not of the live profiles store.
pub fn export_profiles(path: &Path, profiles: &[Profile]) -> Result<()> {
    let file = ProfileFile {
        schema_version: SETTINGS_SCHEMA_VERSION,
        exported_by: APP_NAME.into(),
        profiles: profiles.to_vec(),
    };
    write_json_atomic(path, &file, false)
}

/// Read an import/export document. Both `{ "profiles": [...] }` and a plain
/// JSON array are accepted. Invalid documents return an error with position
/// details and do not alter the caller's store.
pub fn read_profile_document(path: &Path) -> Result<Vec<Profile>> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("无法读取配置导入文件 {}", path.display()))?;
    let value: Value = serde_json::from_str(&text)
        .with_context(|| format!("配置导入文件不是有效 JSON：{}", path.display()))?;
    let profiles_value = if value.is_array() {
        value
    } else {
        value
            .get("profiles")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("导入文件缺少 `profiles` 数组"))?
    };
    let mut profiles: Vec<Profile> =
        serde_json::from_value(profiles_value).context("导入文件中的配置字段类型不正确")?;
    if profiles.is_empty() {
        bail!("导入文件中没有场地配置");
    }
    for profile in &mut profiles {
        profile.sanitize();
    }
    Ok(profiles)
}

/// Import profiles into the store without overwriting existing entries.
pub fn import_profiles(path: &Path, store: &mut ProfileStore) -> Result<usize> {
    let profiles = read_profile_document(path)?;
    let (added, warnings) = store.merge_imported(profiles);
    if !warnings.is_empty() {
        log::warn!("{}", warnings.join("; "));
    }
    Ok(added)
}

// Keep these imports exercised in tests even if UI code evolves.
#[allow(dead_code)]
fn _type_anchors() {
    let _ = (
        Calibration::default(),
        VirtualDisplayPrefs::default(),
        HotkeySettings::default(),
        MonitorKey::default(),
        SourceChoice::default(),
        AppSettings::default(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calibration::Rotation;
    use crate::model::{OutputMode, SamplingFilter, ThemePreference};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "displaystretch-test-{}-{}-{}",
            std::process::id(),
            id,
            tag
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn settings_roundtrip_keeps_all_fields() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("settings.json");
        let mut settings = AppSettings::default();
        settings.calibration.left = 0.11;
        settings.calibration.right = 0.09;
        settings.calibration.top = 0.02;
        settings.calibration.bottom = 0.03;
        settings.calibration.reference_aspect = 0.625;
        settings.calibration.rotation = Rotation::Deg90;
        settings.mode = OutputMode::VirtualWide;
        settings.capture_filter = SamplingFilter::Lanczos;
        settings.hdr_enabled = true;
        settings.theme = ThemePreference::Dark;
        settings.virtual_display.b_auto = false;
        settings.virtual_display.b_width = 3200;
        settings.virtual_display.b_height = 1080;
        settings.target = Some(MonitorKey {
            gdi_device: "\\\\.\\DISPLAY2".into(),
            adapter_luid: 0x0000_0001_0000_0002,
            target_id: 7,
        });
        save_settings(&path, &settings).unwrap();

        let loaded = load_settings(&path);
        assert!(!loaded.parse_failed);
        assert_eq!(loaded.value, settings);
        assert_eq!(loaded.value.calibration.left, 0.11);
        assert_eq!(loaded.value.target.as_ref().unwrap().target_id, 7);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn missing_settings_fields_get_defaults_and_a_warning() {
        let dir = temp_dir("missing-fields");
        let path = dir.join("settings.json");
        fs::write(
            &path,
            r#"{"calibration":{"left":0.05,"right":0.1,"top":0.0,"bottom":0.0,"reference_aspect":0.8,"rotation":"deg90"},"mode":"window","theme":"dark"}"#,
        )
        .unwrap();
        let original = fs::read(&path).unwrap();
        let loaded = load_settings(&path);
        assert!(!loaded.parse_failed);
        assert!(loaded.missing_fields);
        assert!(loaded.has_warnings());
        assert_eq!(loaded.value.calibration.left, 0.05);
        assert_eq!(loaded.value.calibration.rotation, Rotation::Deg90);
        assert_eq!(loaded.value.mode, OutputMode::Window);
        assert_eq!(loaded.value.theme, ThemePreference::Dark);
        assert_eq!(loaded.value.capture_filter, SamplingFilter::Bicubic);
        assert_eq!(loaded.value.virtual_display.a3_width, 1920);
        assert_eq!(
            fs::read(&path).unwrap(),
            original,
            "load must not touch disk"
        );
    }

    #[test]
    fn corrupt_settings_file_falls_back_without_overwriting() {
        let dir = temp_dir("corrupt");
        let path = dir.join("settings.json");
        let corrupt = b"{ this is not json !!!";
        fs::write(&path, corrupt).unwrap();
        let loaded = load_settings(&path);
        assert!(loaded.parse_failed);
        assert_eq!(loaded.value, AppSettings::default());
        assert!(loaded.warnings.iter().any(|w| w.contains("解析失败")));
        assert_eq!(
            fs::read(&path).unwrap(),
            corrupt,
            "corrupt file must survive load"
        );

        // A later explicit save archives the corrupt bytes first, then writes.
        let mut new_settings = AppSettings::default();
        new_settings.hdr_enabled = true;
        save_settings(&path, &new_settings).unwrap();
        let entries: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        let archived = entries
            .iter()
            .find(|n| n.contains(".invalid-"))
            .expect("archive exists");
        assert_eq!(fs::read(dir.join(archived)).unwrap(), corrupt);
        let reloaded = load_settings(&path);
        assert!(!reloaded.parse_failed);
        assert!(reloaded.value.hdr_enabled);
    }

    #[test]
    fn invalid_numeric_values_are_clamped_in_memory_but_file_is_untouched() {
        let dir = temp_dir("clamp");
        let path = dir.join("settings.json");
        fs::write(
            &path,
            r#"{"calibration":{"left":9.0,"right":-3.0,"top":0.6,"bottom":0.45,"reference_aspect":0.0001,"rotation":"deg0","perspective_enabled":false,"quad":[[0,0],[1,0],[1,1],[0,1]]},"virtual_display":{"a3_width":1,"a3_height":1,"b_auto":true,"b_width":8,"b_height":8,"refresh_hz":9999,"disable_on_exit":true}}"#,
        )
        .unwrap();
        let original = fs::read(&path).unwrap();
        let loaded = load_settings(&path);
        assert!(!loaded.parse_failed);
        assert!(loaded.sanitized);
        assert_eq!(loaded.value.calibration.left, 0.45);
        assert_eq!(loaded.value.calibration.right, 0.0);
        assert_eq!(loaded.value.calibration.reference_aspect, 0.25);
        assert!(loaded.value.calibration.left + loaded.value.calibration.right <= 0.90001);
        assert_eq!(loaded.value.virtual_display.a3_width, 1920);
        assert_eq!(loaded.value.virtual_display.refresh_hz, 240);
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn profiles_crud_roundtrip_and_duplicate_names() {
        let dir = temp_dir("profiles");
        let path = dir.join("profiles.json");
        let mut store = ProfileStore::default();
        let mut p = Profile::default();
        p.name = "  大厅 A  ".into();
        p.default_mode = OutputMode::VirtualWide;
        p.calibration.reference_aspect = 0.5;
        store.upsert(p.clone()).unwrap();
        p.default_mode = OutputMode::MirrorPrimary;
        p.name = "大厅 a".into();
        store.upsert(p.clone()).unwrap();
        assert_eq!(store.profiles.len(), 1);
        assert_eq!(store.profiles[0].default_mode, OutputMode::MirrorPrimary);
        assert_eq!(store.profiles[0].name, "大厅 A");
        save_profiles(&path, &store).unwrap();

        let mut loaded = load_profiles(&path);
        assert!(!loaded.parse_failed);
        assert_eq!(loaded.value.profiles.len(), 1);
        assert_eq!(loaded.value.profiles[0].name, "大厅 A");
        assert_eq!(loaded.value.profiles[0].calibration.reference_aspect, 0.5);
        assert!(loaded.value.get("大厅 a").is_some());
        assert!(loaded.value.remove("大厅 A"));
        assert!(loaded.value.is_empty());
        assert!(store.upsert(Profile::default()).is_err());
        let mut control = Profile::default();
        control.name = "bad\nname".into();
        assert!(store.upsert(control).is_err());
    }

    #[test]
    fn corrupt_profiles_fall_back_and_are_preserved() {
        let dir = temp_dir("profile-corrupt");
        let path = dir.join("profiles.json");
        let corrupt = b"{\"profiles\": [ {\"name\": \"x\" ";
        fs::write(&path, corrupt).unwrap();
        let loaded = load_profiles(&path);
        assert!(loaded.parse_failed);
        assert!(loaded.value.is_empty());
        assert_eq!(fs::read(&path).unwrap(), corrupt);
        save_profiles(&path, &ProfileStore::default()).unwrap();
        let archives: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().contains(".invalid-"))
            .collect();
        assert_eq!(archives.len(), 1);
        assert_eq!(fs::read(&archives[0]).unwrap(), corrupt);
    }

    #[test]
    fn profile_export_import_merges_without_overwriting() {
        let dir = temp_dir("import");
        let export_path = dir.join("venue-export.json");
        let mut source = ProfileStore::default();
        let mut p = Profile::default();
        p.name = "舞台".into();
        p.calibration.left = 0.05;
        p.default_mode = OutputMode::VirtualWide;
        p.capture_filter = SamplingFilter::Lanczos;
        p.hdr_enabled = true;
        source.upsert(p.clone()).unwrap();
        export_profiles(&export_path, &source.profiles).unwrap();

        let mut target = ProfileStore::default();
        target.upsert(p.clone()).unwrap();
        let added = import_profiles(&export_path, &mut target).unwrap();
        assert_eq!(added, 1);
        assert_eq!(target.profiles.len(), 2);
        assert_eq!(target.profiles[1].name, "舞台 (导入 1)");
        assert_eq!(
            target.profiles[0].calibration,
            target.profiles[1].calibration
        );
        assert!(source.profiles[0].name == "舞台");

        // Invalid import leaves store unchanged.
        let bad_path = dir.join("bad.json");
        fs::write(&bad_path, "{bad").unwrap();
        let before = target.profiles.clone();
        assert!(import_profiles(&bad_path, &mut target).is_err());
        assert_eq!(target.profiles, before);
    }

    #[test]
    fn profiles_do_not_serialize_volatile_target_or_window_handles() {
        let _dir = temp_dir("anchors");
        let mut settings = AppSettings::default();
        settings.target = Some(MonitorKey {
            gdi_device: "\\\\.\\DISPLAY9".into(),
            adapter_luid: 42,
            target_id: 3,
        });
        settings.source = SourceChoice::Window {
            hwnd: 123456,
            title: "Deck".into(),
        };
        let profile = Profile::from_settings("A", &settings);
        let json = serde_json::to_string(&profile).unwrap();
        assert!(!json.contains("hmonitor"));
        assert!(!json.contains("HWND"));
        assert!(!json.contains("123456"));
        assert!(!json.contains("DISPLAY9"));
        assert!(!json.to_lowercase().contains("hwnd"));
    }
}
