use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use chrono::Utc;
use furphy_lib::commands::settings::update_settings;
use furphy_lib::db::import_v1::import_from_v1;
use furphy_lib::db::migrate::run_migrations;
use furphy_lib::db::open_connection;
use furphy_lib::jobs::runner::JobRunner;
use furphy_lib::net::policy::NetworkPolicy;
use furphy_lib::paths::get_db_path;
use furphy_lib::system::game::TEST_ENV_LOCK;
use furphy_lib::system::schedule::{
    auto_install_decision, effective_last_run_at, register_live_scheduler, AutoInstallDecision,
    Scheduler, DEFAULT_INTERVAL_MINUTES, FIRST_CYCLE_DELAY_SECS, MAX_INTERVAL_MINUTES,
    MIN_INTERVAL_MINUTES, RETRY_MINUTES_ON_BUSY,
};
use furphy_lib::system::tray_status::{
    TrayStateSnapshot, STATUS_DONE_UPDATED, STATUS_IDLE, STATUS_WAITING_BUSY,
};
use rusqlite::params;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, Notify, oneshot};
use zip::write::{SimpleFileOptions, ZipWriter};

static E2E_SCHED_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

struct SandboxGuard {
    wow_root: PathBuf,
    local_data: PathBuf,
    orig_dev: Option<String>,
    orig_wowroot: Option<String>,
    orig_localappdata: Option<String>,
    orig_wow_running: Option<String>,
    orig_cf_baseurl: Option<String>,
    orig_mock_power: Option<String>,
}

impl SandboxGuard {
    fn new(tag: &str) -> Self {
        let _env_lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let id = uuid::Uuid::new_v4();
        let wow_root = std::env::temp_dir().join(format!("furphy always on wow ({}-{})", tag, id));
        let local_data = std::env::temp_dir().join(format!("furphy always on data ({}-{})", tag, id));

        std::fs::create_dir_all(wow_root.join("_retail_").join("Interface").join("AddOns")).unwrap();
        std::fs::create_dir_all(wow_root.join("_retail_").join("WTF")).unwrap();
        std::fs::create_dir_all(&local_data).unwrap();
        std::fs::write(
            wow_root.join(".build.info"),
            "Product!STRING:0|Version!STRING:0\nwow|12.1.0.56819\n",
        )
        .unwrap();

        let guard = Self {
            wow_root: wow_root.clone(),
            local_data: local_data.clone(),
            orig_dev: std::env::var("FURPHY_DEV").ok(),
            orig_wowroot: std::env::var("FURPHY_DEV_WOWROOT").ok(),
            orig_localappdata: std::env::var("LOCALAPPDATA").ok(),
            orig_wow_running: std::env::var("FURPHY_TEST_WOW_RUNNING").ok(),
            orig_cf_baseurl: std::env::var("FURPHY_TEST_CF_BASEURL").ok(),
            orig_mock_power: std::env::var("FURPHY_TEST_MOCK_POWER").ok(),
        };

        std::env::set_var("FURPHY_DEV", "1");
        std::env::set_var("FURPHY_DEV_WOWROOT", wow_root.to_str().unwrap());
        std::env::set_var("LOCALAPPDATA", local_data.to_str().unwrap());
        std::env::set_var("FURPHY_TEST_WOW_RUNNING", "0");
        std::env::set_var("FURPHY_TEST_MOCK_POWER", "1");
        guard
    }

    fn set_cf_base_url(&self, url: &str) {
        let _env_lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("FURPHY_TEST_CF_BASEURL", url);
    }

    fn set_wow_running(&self, running: bool) {
        let _env_lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("FURPHY_TEST_WOW_RUNNING", if running { "1" } else { "0" });
    }

    fn db_path(&self) -> PathBuf {
        get_db_path()
    }
}

impl Drop for SandboxGuard {
    fn drop(&mut self) {
        let _env_lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        restore_env("FURPHY_DEV", self.orig_dev.as_deref());
        restore_env("FURPHY_DEV_WOWROOT", self.orig_wowroot.as_deref());
        restore_env("LOCALAPPDATA", self.orig_localappdata.as_deref());
        restore_env("FURPHY_TEST_WOW_RUNNING", self.orig_wow_running.as_deref());
        restore_env("FURPHY_TEST_CF_BASEURL", self.orig_cf_baseurl.as_deref());
        restore_env("FURPHY_TEST_MOCK_POWER", self.orig_mock_power.as_deref());

        let _ = std::fs::remove_dir_all(&self.wow_root);
        let _ = std::fs::remove_dir_all(&self.local_data);
    }
}

fn restore_env(key: &str, val: Option<&str>) {
    match val {
        Some(v) => std::env::set_var(key, v),
        None => std::env::remove_var(key),
    }
}

fn setup_retail_db(db_path: &PathBuf) {
    let mut conn = open_connection(db_path).unwrap();
    run_migrations(&mut conn).unwrap();
    conn.execute(
        "UPDATE flavours SET installed = 1, client_build = '12.1.0', client_interface = 120100 WHERE id = 'retail'",
        [],
    )
    .unwrap();
}

fn build_addon_zip(folder: &str, version: &str) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file(format!("{}/{}.toc", folder, folder), opts).unwrap();
        zip.write_all(
            format!(
                "## Interface: 120100\n## Title: {}\n## Version: {}\nCore.lua\n",
                folder, version
            )
            .as_bytes(),
        )
        .unwrap();
        zip.start_file(format!("{}/Core.lua", folder), opts).unwrap();
        zip.write_all(format!("-- version {}\n", version).as_bytes()).unwrap();
        zip.finish().unwrap();
    }
    cursor.into_inner()
}

struct StubCfUpdateServer {
    base_url: String,
    gate_started_rx: Option<oneshot::Receiver<()>>,
    gate_release: Arc<Notify>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for StubCfUpdateServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn start_stub_cf_server(zip_bytes: Vec<u8>, gate_files_request: bool) -> StubCfUpdateServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://127.0.0.1:{}", addr.port());

    let (started_tx, started_rx) = oneshot::channel::<()>();
    let started_tx = Arc::new(std::sync::Mutex::new(Some(started_tx)));
    let gate_release = Arc::new(Notify::new());
    let gate_fired = Arc::new(AtomicBool::new(false));
    let zip_arc = Arc::new(zip_bytes);

    let release_clone = Arc::clone(&gate_release);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let started_tx = Arc::clone(&started_tx);
            let gate_release = Arc::clone(&release_clone);
            let gate_fired = Arc::clone(&gate_fired);
            let zip_data = Arc::clone(&zip_arc);

            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");

                if gate_files_request
                    && path.contains("/files")
                    && !path.contains("/download")
                    && !gate_fired.swap(true, Ordering::SeqCst)
                {
                    if let Some(tx) = started_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    gate_release.notified().await;
                }

                if path.contains("/download") {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        zip_data.len()
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(&zip_data).await;
                } else {
                    let body = json!({
                        "data": [{
                            "id": 20,
                            "displayName": "AlphaAddon 2.0.0",
                            "fileName": "AlphaAddon-2.0.0.zip",
                            "fileLength": zip_data.len(),
                            "releaseType": 1,
                            "projectId": 1001,
                            "gameVersions": ["12.1.0"],
                            "gameVersionTypeIds": [517],
                            "dateCreated": "2026-11-27T00:00:00Z"
                        }]
                    })
                    .to_string();

                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                }
            });
        }
    });

    StubCfUpdateServer {
        base_url,
        gate_started_rx: Some(started_rx),
        gate_release,
        handle,
    }
}

#[tokio::test]
async fn test_e2e_background_cycle_installs_updates_with_window_open_and_game_running() {
    let _suite_lock = E2E_SCHED_LOCK.lock().await;
    let sandbox = SandboxGuard::new("window-open-wow");
    let db_path = sandbox.db_path();
    setup_retail_db(&db_path);

    let addon_dir = sandbox.wow_root.join("_retail_").join("Interface").join("AddOns").join("AlphaAddon");
    std::fs::create_dir_all(&addon_dir).unwrap();
    std::fs::write(
        addon_dir.join("AlphaAddon.toc"),
        "## Interface: 120100\n## Title: AlphaAddon\n## Version: 1.0.0\n",
    )
    .unwrap();

    {
        let conn = open_connection(&db_path).unwrap();
        conn.execute(
            "INSERT INTO addons (id, flavour, source, project_id, name, version, file_id, release_type, ignore_updates, auto_update) \
             VALUES ('retail:cf:1001', 'retail', 'curseforge', 1001, 'AlphaAddon', '1.0.0', '10', 1, 0, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO addon_folders (flavour, folder, addon_id) VALUES ('retail', 'AlphaAddon', 'retail:cf:1001')",
            [],
        )
        .unwrap();
    }

    let zip_bytes = build_addon_zip("AlphaAddon", "2.0.0");
    let server = start_stub_cf_server(zip_bytes, false).await;
    sandbox.set_cf_base_url(&server.base_url);
    sandbox.set_wow_running(true);

    let policy = Arc::new(NetworkPolicy::new());
    let runner = Arc::new(JobRunner::new(policy));
    let scheduler = Scheduler::new(runner, TrayStateSnapshot::default()).with_window_probe(|| true);

    let snap = scheduler
        .run_cycle(false)
        .await
        .expect("automatic cycle must run with window open and WoW running");

    assert_eq!(snap.status, STATUS_DONE_UPDATED);
    assert_eq!(snap.updated, 1);
    assert_eq!(snap.updated_names, vec!["AlphaAddon".to_string()]);
    assert!(snap.reload_needed, "reload_needed must be true when updated while WoW runs");

    let toc_after = std::fs::read_to_string(addon_dir.join("AlphaAddon.toc")).unwrap();
    assert!(toc_after.contains("2.0.0"), "expected installed v2.0.0 TOC on disk, got: {}", toc_after);

    let conn = open_connection(&db_path).unwrap();
    let bg_job_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE kind = 'update-all-flavours' AND state = 'completed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(bg_job_count, 1);
}

#[tokio::test]
async fn test_e2e_background_cycle_defers_when_runner_busy() {
    let _suite_lock = E2E_SCHED_LOCK.lock().await;
    let sandbox = SandboxGuard::new("runner-busy");
    let db_path = sandbox.db_path();
    setup_retail_db(&db_path);

    {
        let conn = open_connection(&db_path).unwrap();
        conn.execute(
            "INSERT INTO addons (id, flavour, source, project_id, name, version, file_id, release_type, ignore_updates, auto_update) \
             VALUES ('retail:cf:1001', 'retail', 'curseforge', 1001, 'AlphaAddon', '2.0.0', '20', 1, 0, 1)",
            [],
        )
        .unwrap();
    }

    let zip_bytes = build_addon_zip("AlphaAddon", "2.0.0");
    let mut server = start_stub_cf_server(zip_bytes, true).await;
    sandbox.set_cf_base_url(&server.base_url);

    let policy = Arc::new(NetworkPolicy::new());
    let runner = Arc::new(JobRunner::new(policy));
    let scheduler = Scheduler::new(Arc::clone(&runner), TrayStateSnapshot::default()).with_window_probe(|| false);

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let runner_busy_task = Arc::clone(&runner);
            let db_for_task = db_path.clone();
            let active = tokio::task::spawn_local(async move {
                let mut conn = open_connection(&db_for_task).unwrap();
                runner_busy_task.run_job(&mut conn, "check", Some("retail"), json!({})).await
            });

            server.gate_started_rx.take().unwrap().await.unwrap();

            let before = Utc::now();
            let snap = scheduler
                .run_cycle(false)
                .await
                .expect("busy deferral must return Ok snapshot");
            assert_eq!(snap.status, STATUS_WAITING_BUSY);
            let defer_secs = (snap.next_run_at.expect("next_run_at set") - before).num_seconds();
            assert!(
                defer_secs >= (RETRY_MINUTES_ON_BUSY * 60 - 5) && defer_secs <= (RETRY_MINUTES_ON_BUSY * 60 + 5),
                "expected ~{}s busy deferral, got {}s",
                RETRY_MINUTES_ON_BUSY * 60,
                defer_secs
            );

            server.gate_release.notify_one();
            active.await.unwrap().expect("in-flight check should finish cleanly");
        })
        .await;
}

#[test]
fn test_self_updater_auto_install_still_respects_window_open() {
    assert_eq!(
        auto_install_decision(true, true, false, true, false),
        AutoInstallDecision::SkipWindowOpen
    );
    assert_eq!(
        auto_install_decision(true, true, false, false, false),
        AutoInstallDecision::Install
    );
}

#[test]
fn test_interval_defaults_and_15_to_1440_clamping() {
    assert_eq!(MIN_INTERVAL_MINUTES, 15);
    assert_eq!(DEFAULT_INTERVAL_MINUTES, 30);
    assert_eq!(MAX_INTERVAL_MINUTES, 1440);

    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    run_migrations(&mut conn).unwrap();

    // Unset -> default 30m
    assert_eq!(Scheduler::get_effective_interval_minutes(&conn), 30);

    // Below minimum -> clamps to 15m
    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('backgroundIntervalMinutes', '5')",
        [],
    )
    .unwrap();
    assert_eq!(Scheduler::get_effective_interval_minutes(&conn), 15);

    // Valid 15m and 20m stay intact
    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('backgroundIntervalMinutes', '15')",
        [],
    )
    .unwrap();
    assert_eq!(Scheduler::get_effective_interval_minutes(&conn), 15);

    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('backgroundIntervalMinutes', '20')",
        [],
    )
    .unwrap();
    assert_eq!(Scheduler::get_effective_interval_minutes(&conn), 20);

    // Above maximum -> clamps to 1440m
    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('backgroundIntervalMinutes', '5000')",
        [],
    )
    .unwrap();
    assert_eq!(Scheduler::get_effective_interval_minutes(&conn), 1440);

    // v1 import also clamps <15 to 15 and keeps 20 as 20
    let temp = std::env::temp_dir().join(format!("furphy v1 clamp (test) {}", uuid::Uuid::new_v4()));
    let v1_low = temp.join("v1_low");
    let v1_mid = temp.join("v1_mid");
    let v2_data = temp.join("v2_data");
    std::fs::create_dir_all(&v1_low).unwrap();
    std::fs::create_dir_all(&v1_mid).unwrap();
    std::fs::create_dir_all(&v2_data).unwrap();

    std::fs::write(v1_low.join("settings.json"), r#"{"backgroundIntervalMinutes": 5}"#).unwrap();
    let mut c_low = rusqlite::Connection::open_in_memory().unwrap();
    run_migrations(&mut c_low).unwrap();
    import_from_v1(&mut c_low, &v1_low, &v2_data, false).unwrap();
    let val_low: String = c_low
        .query_row("SELECT value FROM settings WHERE key = 'backgroundIntervalMinutes'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(val_low, "15");

    std::fs::write(v1_mid.join("settings.json"), r#"{"backgroundIntervalMinutes": 20}"#).unwrap();
    let mut c_mid = rusqlite::Connection::open_in_memory().unwrap();
    run_migrations(&mut c_mid).unwrap();
    import_from_v1(&mut c_mid, &v1_mid, &v2_data, false).unwrap();
    let val_mid: String = c_mid
        .query_row("SELECT value FROM settings WHERE key = 'backgroundIntervalMinutes'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(val_mid, "20");

    let _ = std::fs::remove_dir_all(&temp);
}

#[test]
fn test_effective_last_run_at_only_counts_update_all_flavours() {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    run_migrations(&mut conn).unwrap();

    let now = Utc::now();
    let check_ts = (now - chrono::Duration::minutes(1)).to_rfc3339();
    let sync_ts = (now - chrono::Duration::minutes(2)).to_rfc3339();
    let cycle_ts = (now - chrono::Duration::minutes(45)).to_rfc3339();

    conn.execute(
        "INSERT INTO jobs (id, kind, state, started_at, finished_at) VALUES ('j-check', 'check', 'completed', ?1, ?1)",
        params![check_ts],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO jobs (id, kind, state, started_at, finished_at) VALUES ('j-sync', 'sync', 'completed', ?1, ?1)",
        params![sync_ts],
    )
    .unwrap();

    let empty_snap = TrayStateSnapshot::default();
    assert!(
        effective_last_run_at(&conn, &empty_snap).is_none(),
        "check and sync rows must not count as a background update-all-flavours cycle"
    );

    conn.execute(
        "INSERT INTO jobs (id, kind, state, started_at, finished_at) VALUES ('j-cycle', 'update-all-flavours', 'completed', ?1, ?1)",
        params![cycle_ts],
    )
    .unwrap();

    let resolved = effective_last_run_at(&conn, &empty_snap).expect("must find update-all-flavours timestamp");
    let expected = chrono::DateTime::parse_from_rfc3339(&cycle_ts)
        .unwrap()
        .with_timezone(&Utc);
    assert_eq!(resolved, expected);
}

#[tokio::test]
async fn test_e2e_update_settings_immediately_reschedules_live_scheduler() {
    let _suite_lock = E2E_SCHED_LOCK.lock().await;
    let sandbox = SandboxGuard::new("live-reschedule");
    let db_path = sandbox.db_path();
    setup_retail_db(&db_path);

    let now = Utc::now();
    let last_run = now - chrono::Duration::minutes(20);
    let mut initial = TrayStateSnapshot::default();
    initial.last_run_at = Some(last_run);
    initial.next_run_at = Some(last_run + chrono::Duration::minutes(120));

    {
        let conn = open_connection(&db_path).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('backgroundUpdates', 'true')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('backgroundIntervalMinutes', '120')",
            [],
        )
        .unwrap();
        Scheduler::persist_tray_state(&conn, &initial).unwrap();
    }

    let policy = Arc::new(NetworkPolicy::new());
    let runner = Arc::new(JobRunner::new(policy));
    let scheduler = Arc::new(Scheduler::new(runner, initial));
    register_live_scheduler(&scheduler);

    // 1. Shorten 120m -> 30m: last_run was 20m ago so next_run_at drops immediately to ~10m from now.
    update_settings("backgroundIntervalMinutes".into(), json!(30)).unwrap();
    {
        let snap = scheduler.get_snapshot().lock().await.clone();
        let secs = (snap.next_run_at.expect("next_run_at set") - Utc::now()).num_seconds();
        assert!(
            secs >= 580 && secs <= 610,
            "expected ~600s after changing 120m -> 30m, got {}s",
            secs
        );
    }

    // 2. Shorten 30m -> 15m: now overdue (20m >= 15m), so next_run_at drops promptly to ~90s.
    update_settings("backgroundIntervalMinutes".into(), json!(15)).unwrap();
    {
        let snap = scheduler.get_snapshot().lock().await.clone();
        let secs = (snap.next_run_at.expect("next_run_at set") - Utc::now()).num_seconds();
        assert!(
            secs >= FIRST_CYCLE_DELAY_SECS - 10 && secs <= FIRST_CYCLE_DELAY_SECS + 10,
            "expected ~{}s prompt schedule when overdue, got {}s",
            FIRST_CYCLE_DELAY_SECS,
            secs
        );
    }

    // 3. Disable backgroundUpdates via update_settings -> clears next_run_at and updates core_text.
    update_settings("backgroundUpdates".into(), json!(false)).unwrap();
    {
        let snap = scheduler.get_snapshot().lock().await.clone();
        assert_eq!(snap.status, STATUS_IDLE);
        assert!(snap.next_run_at.is_none());
        assert_eq!(snap.core_text, "Background updates off");
    }

    // 4. Re-enable backgroundUpdates via update_settings -> immediately restores schedule.
    update_settings("backgroundUpdates".into(), json!(true)).unwrap();
    {
        let snap = scheduler.get_snapshot().lock().await.clone();
        let secs = (snap.next_run_at.expect("next_run_at restored") - Utc::now()).num_seconds();
        assert!(
            secs >= FIRST_CYCLE_DELAY_SECS - 10 && secs <= FIRST_CYCLE_DELAY_SECS + 10,
            "expected ~{}s on re-enable, got {}s",
            FIRST_CYCLE_DELAY_SECS,
            secs
        );
    }

    // 5. Direct refresh_schedule_from_settings works standalone when interval changes to 60m.
    {
        let conn = open_connection(&db_path).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('backgroundIntervalMinutes', '60')",
            [],
        )
        .unwrap();
        let refreshed = scheduler.refresh_schedule_from_settings(&conn);
        let secs = (refreshed.next_run_at.expect("next_run_at set") - Utc::now()).num_seconds();
        assert!(
            secs >= 2380 && secs <= 2410,
            "expected ~2400s (40m remaining of 60m), got {}s",
            secs
        );
    }
}
