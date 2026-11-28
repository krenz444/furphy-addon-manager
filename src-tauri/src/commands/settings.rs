use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use crate::db::open_connection;
use crate::db::repo::get_settings_map;
use crate::engine::import_list::{export_addon_list_v2_with_options, import_addon_list};
use crate::net::policy::NetworkPolicy;
use crate::paths::{detect_wow_root, get_data_dir, get_db_path, is_dev};

#[derive(Debug, Serialize, Deserialize)]
pub struct DiagnosticItemDto {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MigrationBackupDto {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
}

#[tauri::command]
pub fn get_settings() -> Result<HashMap<String, Value>, String> {
    let db_path = get_db_path();
    let conn = open_connection(&db_path).map_err(|e| e.to_string())?;
    let mut map = get_settings_map(&conn).map_err(|e| e.to_string())?;

    // Token is write-only, show ONLY whether token is set!
    let has_token = match map.get("githubToken") {
        Some(Value::String(s)) => !s.trim().is_empty(),
        _ => false,
    };
    map.remove("githubToken");
    map.insert("hasGithubToken".to_string(), Value::Bool(has_token));

    Ok(map)
}

#[tauri::command]
pub fn update_settings(key: String, value: Value) -> Result<(), String> {
    let db_path = get_db_path();
    let conn = open_connection(&db_path).map_err(|e| e.to_string())?;
    let stored_value = if key == "backgroundIntervalMinutes" {
        if let Some(mins) = value
            .as_i64()
            .or_else(|| value.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        {
            let clamped = mins.clamp(
                crate::system::schedule::MIN_INTERVAL_MINUTES,
                crate::system::schedule::MAX_INTERVAL_MINUTES,
            );
            Value::from(clamped)
        } else {
            value
        }
    } else {
        value
    };
    let json_str = serde_json::to_string(&stored_value).map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
        rusqlite::params![key, json_str],
    )
    .map_err(|e| e.to_string())?;
    crate::net::ip_mode::apply_setting(&key, &stored_value);
    if key == "backgroundIntervalMinutes" || key == "backgroundUpdates" {
        crate::system::schedule::sync_live_scheduler_from_settings(&conn);
    }
    crate::db::export_v1::trigger_dual_write_if_v1_exists(&conn);
    Ok(())
}

#[tauri::command]
pub fn set_flavour_install_path(flavour: String, path: String) -> Result<crate::db::repo::FlavourDto, String> {
    let clean_path = path.trim();
    if clean_path.is_empty() {
        return Err("Path cannot be empty".into());
    }
    let p = std::path::PathBuf::from(clean_path);
    if !p.exists() {
        return Err(format!("The specified directory does not exist: {}", clean_path));
    }

    let db_path = get_db_path();
    let mut conn = open_connection(&db_path).map_err(|e| e.to_string())?;

    if !crate::engine::flavours::FLAVOUR_DEFS.iter().any(|d| d.id == flavour) {
        return Err(format!("Unknown game flavour: {}", flavour));
    }

    crate::db::repo::set_flavour_custom_root(&conn, &flavour, clean_path).map_err(|e| e.to_string())?;

    let wow_root = detect_wow_root(None).ok();
    let installed = crate::engine::flavours::detect_all_installed_flavours(&conn, wow_root.as_deref());
    let _ = crate::engine::flavours::sync_installed_flavours_to_db(&mut conn, &installed);

    let flavours = crate::db::repo::get_installed_flavours_db(&conn).map_err(|e| e.to_string())?;
    let mut dto = flavours
        .into_iter()
        .find(|f| f.id == flavour)
        .ok_or_else(|| format!("Flavour '{}' could not be resolved after update", flavour))?;

    if let Some(inst) = installed.iter().find(|i| i.id == flavour) {
        dto.addons_path = Some(inst.addons_path.to_string_lossy().to_string());
    }

    Ok(dto)
}

#[tauri::command]
pub fn reset_flavour_install_path(flavour: String) -> Result<crate::db::repo::FlavourDto, String> {
    let db_path = get_db_path();
    let mut conn = open_connection(&db_path).map_err(|e| e.to_string())?;

    crate::db::repo::reset_flavour_custom_root(&conn, &flavour).map_err(|e| e.to_string())?;

    let wow_root = detect_wow_root(None).ok();
    let installed = crate::engine::flavours::detect_all_installed_flavours(&conn, wow_root.as_deref());
    let _ = crate::engine::flavours::sync_installed_flavours_to_db(&mut conn, &installed);

    let flavours = crate::db::repo::get_installed_flavours_db(&conn).map_err(|e| e.to_string())?;
    let mut dto = flavours
        .into_iter()
        .find(|f| f.id == flavour)
        .unwrap_or_else(|| {
            let def = crate::engine::flavours::FLAVOUR_DEFS
                .iter()
                .find(|d| d.id == flavour);
            crate::db::repo::FlavourDto {
                id: flavour.clone(),
                folder: def.map(|d| d.folder.to_string()).unwrap_or_default(),
                label: def.map(|d| d.label.to_string()).unwrap_or_else(|| flavour.clone()),
                product: def.map(|d| d.product.to_string()),
                installed: false,
                client_build: None,
                client_interface: None,
                custom_root: None,
                addons_path: None,
            }
        });

    if let Some(inst) = installed.iter().find(|i| i.id == flavour) {
        dto.addons_path = Some(inst.addons_path.to_string_lossy().to_string());
    }

    Ok(dto)
}

#[tauri::command]
pub fn export_list(
    flavour: String,
    include_wtf: bool,
    path: Option<String>,
) -> Result<String, String> {
    let db_path = get_db_path();
    let conn = open_connection(&db_path).map_err(|e| e.to_string())?;
    let wow_root = detect_wow_root(None).ok();
    let flv_clean = flavour.trim_matches('_');
    let flv_folder = format!("_{}_", flv_clean);

    let dest = if let Some(p) = path {
        PathBuf::from(p)
    } else {
        let filename = format!(
            "furphy-addons-{}-{}.json",
            flv_clean,
            chrono::Utc::now().format("%Y%m%d")
        );
        get_data_dir().join(filename)
    };

    export_addon_list_v2_with_options(
        &conn,
        &flavour,
        &dest,
        include_wtf,
        wow_root.as_deref(),
        Some(&flv_folder),
    )?;

    Ok(dest.to_string_lossy().to_string())
}

#[tauri::command]
pub fn import_list(path: Option<String>, flavour: String) -> Result<usize, String> {
    let db_path = get_db_path();
    let mut conn = open_connection(&db_path).map_err(|e| e.to_string())?;
    let target_path = if let Some(p) = path {
        PathBuf::from(p)
    } else {
        let data_dir = get_data_dir();
        let mut newest: Option<PathBuf> = None;
        if let Ok(entries) = std::fs::read_dir(&data_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() && p.extension().map(|e| e == "json").unwrap_or(false) {
                    if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                        if name.starts_with("furphy-addons-") || name.starts_with("addons-") {
                            newest = Some(p);
                        }
                    }
                }
            }
        }
        newest.ok_or_else(|| "No export file specified and none found in data folder".to_string())?
    };

    if !target_path.exists() {
        return Err(format!("Import file not found: {}", target_path.display()));
    }
    let count = import_addon_list(&mut conn, &flavour, &target_path).map_err(|e| e.to_string())?;
    Ok(count)
}

pub async fn execute_diagnostics(
    policy: &NetworkPolicy,
) -> Result<Vec<DiagnosticItemDto>, String> {
    let mut list = Vec::new();

    // 1. WoW Root
    match detect_wow_root(None) {
        Ok(root) => list.push(DiagnosticItemDto {
            name: "World of Warcraft Root".into(),
            ok: true,
            detail: root.to_string_lossy().to_string(),
        }),
        Err(e) => list.push(DiagnosticItemDto {
            name: "World of Warcraft Root".into(),
            ok: false,
            detail: e.to_string(),
        }),
    }

    // 2. Data directory
    let data_dir = get_data_dir();
    list.push(DiagnosticItemDto {
        name: "Data Directory".into(),
        ok: data_dir.is_dir(),
        detail: data_dir.to_string_lossy().to_string(),
    });

    // 3. Database
    let db_path = get_db_path();
    let (db_ok, db_detail) = match open_connection(&db_path) {
        Ok(c) => match c.query_row("SELECT 1", [], |_| Ok(())) {
            Ok(_) => (true, db_path.to_string_lossy().to_string()),
            Err(e) => (false, format!("{} ({})", db_path.display(), e)),
        },
        Err(e) => (false, format!("{} ({})", db_path.display(), e)),
    };
    list.push(DiagnosticItemDto {
        name: "SQLite Database".into(),
        ok: db_ok,
        detail: db_detail,
    });

    // 4. CurseForge Policy & 24h Fallback (ADR-312)
    let cf_fallback = policy.is_cf_fallback_active().await;
    list.push(DiagnosticItemDto {
        name: "CurseForge Policy".into(),
        ok: true,
        detail: if cf_fallback {
            "24-hour rate fallback active (1 request in flight, 300ms pacing)".into()
        } else {
            "Standard policy active (2 requests in flight, 100ms pacing)".into()
        },
    });

    // 5. Host Breaker status
    let cf_offline = policy.breaker.is_open("curseforge.com");
    let wago_offline = policy.breaker.is_open("addons.wago.io");
    let gh_offline = policy.breaker.is_open("api.github.com");
    list.push(DiagnosticItemDto {
        name: "Host Breakers".into(),
        ok: !cf_offline && !wago_offline && !gh_offline,
        detail: format!(
            "CurseForge: {}, Wago: {}, GitHub: {}",
            if cf_offline { "OFFLINE" } else { "online" },
            if wago_offline { "OFFLINE" } else { "online" },
            if gh_offline { "OFFLINE" } else { "online" }
        ),
    });

    // 6. Running Mode
    list.push(DiagnosticItemDto {
        name: "Application Mode".into(),
        ok: true,
        detail: if is_dev() {
            "Development (Furphy Dev)"
        } else {
            "Production"
        }
        .into(),
    });

    Ok(list)
}

#[tauri::command]
pub async fn run_diagnostics(
    policy: tauri::State<'_, Arc<NetworkPolicy>>,
) -> Result<Vec<DiagnosticItemDto>, String> {
    execute_diagnostics(&policy).await
}

#[tauri::command]
pub fn list_migration_backups() -> Result<Vec<MigrationBackupDto>, String> {
    let mig_dir = get_data_dir().join("migration_backups");
    if !mig_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut list = Vec::new();
    if let Ok(entries) = std::fs::read_dir(mig_dir) {
        for entry in entries.flatten() {
            let meta = entry.metadata().ok();
            let is_file = meta.as_ref().map(|m| m.is_file()).unwrap_or(false);
            if is_file {
                list.push(MigrationBackupDto {
                    name: entry.file_name().to_string_lossy().to_string(),
                    path: entry.path().to_string_lossy().to_string(),
                    size_bytes: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                });
            }
        }
    }
    Ok(list)
}

#[tauri::command]
pub fn delete_migration_backups() -> Result<(), String> {
    let mig_dir = get_data_dir().join("migration_backups");
    if mig_dir.is_dir() {
        let _ = std::fs::remove_dir_all(&mig_dir);
        let _ = std::fs::create_dir_all(&mig_dir);
    }
    Ok(())
}

#[tauri::command]
pub fn quit_app(app: tauri::AppHandle) -> Result<(), String> {
    crate::system::window::request_app_exit(&app);
    Ok(())
}

#[tauri::command]
pub fn set_window_theme(theme: String) -> Result<(), String> {
    let db_path = get_db_path();
    let conn = open_connection(&db_path).map_err(|e| e.to_string())?;
    let val = serde_json::to_string(&theme).map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO settings (key, value) VALUES ('hostTheme', ?1) ON CONFLICT(key) DO UPDATE SET value = ?1",
        rusqlite::params![val],
    )
    .map_err(|e| e.to_string())?;
    let _ = conn.execute(
        "INSERT INTO ui_prefs (key, value) VALUES ('theme', ?1) ON CONFLICT(key) DO UPDATE SET value = ?1",
        rusqlite::params![theme],
    );
    crate::db::export_v1::trigger_dual_write_if_v1_exists(&conn);
    Ok(())
}

#[tauri::command]
pub async fn app_update_check() -> Result<Value, String> {
    let mut status = crate::update::app_update::check_for_updates(None).await?;
    let db_path = get_db_path();
    if let Ok(conn) = open_connection(&db_path) {
        // Keeps an earlier "installer failed to start" for this version, so a manual
        // check does not re-arm the hourly automatic install of a broken installer.
        crate::update::app_update::save_check_result_keeping_install_failure(&conn, &status);
        if let Some(saved) = crate::update::app_update::load_app_update_state(&conn) {
            status = saved;
        }
    }
    serde_json::to_value(&status).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn app_update_install(
    runner: tauri::State<'_, Arc<crate::jobs::runner::JobRunner>>,
) -> Result<(), String> {
    let db_path = get_db_path();
    let conn = open_connection(&db_path).map_err(|e| e.to_string())?;

    let runner_arc = runner.inner().clone();
    let is_busy = runner_arc.is_busy().await;
    let busy_check: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || runner_arc.is_busy_sync());
    let status = crate::update::app_update::load_app_update_state(&conn)
        .ok_or_else(|| "No update state found. Check for updates first.".to_string())?;

    match crate::update::app_update::install_update_with_guard(&status, is_busy, true, Some(busy_check)).await {
        Ok(_) => Ok(()),
        Err(e) => {
            let mut err_status = status.clone();
            err_status.status = "error".into();
            err_status.error = Some(e.clone());
            let _ = crate::update::app_update::save_app_update_state(&conn, &err_status);
            Err(e)
        }
    }
}

#[tauri::command]
pub fn app_update_status() -> Result<Value, String> {
    let db_path = get_db_path();
    let (status, first_run_update) = if let Ok(conn) = open_connection(&db_path) {
        let first_run = crate::update::app_update::check_first_run_after_update(&conn);
        let s = crate::update::app_update::load_app_update_state(&conn).unwrap_or_default();
        (s, first_run)
    } else {
        (crate::update::app_update::AppUpdateStatus::default(), None)
    };

    let mut val = serde_json::to_value(&status).map_err(|e| e.to_string())?;
    if let Value::Object(ref mut map) = val {
        map.insert(
            "first_run_update".into(),
            serde_json::to_value(&first_run_update).unwrap_or(Value::Null),
        );
    }
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    use crate::system::game::TEST_ENV_LOCK;

    #[tokio::test]
    async fn test_execute_diagnostics_fresh_install_lifecycle() {
        let _lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let temp = tempdir().unwrap();
        let fake_data = temp.path().join("AppData (Test User)").join("Local");
        let fake_wow = temp.path().join("World of Warcraft (Fresh Test)");
        let retail_addons = fake_wow.join("_retail_").join("Interface").join("AddOns");
        std::fs::create_dir_all(&retail_addons).unwrap();
        std::fs::create_dir_all(&fake_data).unwrap();

        let old_appdata = std::env::var_os("LOCALAPPDATA");
        let old_wowroot = std::env::var_os("FURPHY_DEV_WOWROOT");

        std::env::set_var("LOCALAPPDATA", &fake_data);
        std::env::set_var("FURPHY_DEV_WOWROOT", &fake_wow);

        // Run migrations on fresh db path
        let db_path = get_db_path();
        let mut conn = open_connection(&db_path).unwrap();
        crate::db::migrate::run_migrations(&mut conn).unwrap();

        let policy = NetworkPolicy::new();
        let diag_res = execute_diagnostics(&policy).await;

        // Restore env vars before asserting
        if let Some(v) = old_appdata {
            std::env::set_var("LOCALAPPDATA", v);
        } else {
            std::env::remove_var("LOCALAPPDATA");
        }
        if let Some(v) = old_wowroot {
            std::env::set_var("FURPHY_DEV_WOWROOT", v);
        } else {
            std::env::remove_var("FURPHY_DEV_WOWROOT");
        }

        assert!(diag_res.is_ok(), "execute_diagnostics failed: {:?}", diag_res);
        let items = diag_res.unwrap();

        // 1. WoW Root must pass
        let wow_item = items.iter().find(|i| i.name == "World of Warcraft Root").unwrap();
        assert!(wow_item.ok, "WoW Root must be OK: {:?}", wow_item);

        // 2. Data directory must pass
        let data_item = items.iter().find(|i| i.name == "Data Directory").unwrap();
        assert!(data_item.ok, "Data directory must exist: {:?}", data_item);

        // 3. SQLite Database must PASS on fresh install and not fail with ExecuteReturnedResults
        let db_item = items.iter().find(|i| i.name == "SQLite Database").unwrap();
        assert!(db_item.ok, "SQLite Database must PASS on fresh install, detail: {}", db_item.detail);
        assert!(!db_item.detail.contains("ExecuteReturnedResults"), "Detail contains ExecuteReturnedResults error: {}", db_item.detail);
        assert!(db_item.detail.ends_with("furphy.db"));
    }
}
