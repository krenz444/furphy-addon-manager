use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use rusqlite::{params, Connection};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use furphy_lib::commands::addons::delete_untracked_addon;
use furphy_lib::db::open_connection;
use furphy_lib::db::schema::INITIAL_SCHEMA;
use furphy_lib::engine::adopt::adopt_candidate_group;
use furphy_lib::engine::check::run_check_for_flavour;
use furphy_lib::engine::integrity::{verify_addon_integrity, IntegrityStatus};
use furphy_lib::engine::scan::scan_untracked_addons;
use furphy_lib::engine::sync::run_sync_for_flavour_with_options;
use furphy_lib::engine::update_policy::SyncOrigin;
use furphy_lib::engine::wtf::{restore_wtf_snapshot, take_wtf_snapshot};
use furphy_lib::engine::wtf_full::{backup_whole_wtf, restore_whole_wtf};
use furphy_lib::net::policy::NetworkPolicy;
use furphy_lib::paths::{get_data_dir, get_db_path};
use furphy_lib::system::game::TEST_ENV_LOCK;

struct EnvSandboxGuard {
    wow_root: PathBuf,
    local_app_data: PathBuf,
    orig_wowroot: Option<String>,
    orig_localappdata: Option<String>,
    orig_wow_running: Option<String>,
    orig_cf_baseurl: Option<String>,
    orig_wago_baseurl: Option<String>,
}

impl EnvSandboxGuard {
    fn new(label: &str) -> Self {
        let orig_wowroot = std::env::var("FURPHY_DEV_WOWROOT").ok();
        let orig_localappdata = std::env::var("LOCALAPPDATA").ok();
        let orig_wow_running = std::env::var("FURPHY_TEST_WOW_RUNNING").ok();
        let orig_cf_baseurl = std::env::var("FURPHY_TEST_CF_BASEURL").ok();
        let orig_wago_baseurl = std::env::var("FURPHY_TEST_WAGO_BASEURL").ok();

        let id = uuid::Uuid::new_v4().simple().to_string();
        // Path includes spaces and parentheses per ADR-307.
        let wow_root = std::env::temp_dir().join(format!("furphy wow running ({}_{})", label, &id[..8]));
        let local_app_data = std::env::temp_dir().join(format!("furphy data ({}_{})", label, &id[..8]));

        fs::create_dir_all(wow_root.join("_retail_").join("Interface").join("AddOns")).unwrap();
        fs::create_dir_all(wow_root.join("_retail_").join("WTF").join("Account").join("ACC1").join("SavedVariables")).unwrap();
        fs::create_dir_all(&local_app_data).unwrap();

        std::env::set_var("FURPHY_DEV_WOWROOT", wow_root.to_str().unwrap());
        std::env::set_var("LOCALAPPDATA", local_app_data.to_str().unwrap());

        Self {
            wow_root,
            local_app_data,
            orig_wowroot,
            orig_localappdata,
            orig_wow_running,
            orig_cf_baseurl,
            orig_wago_baseurl,
        }
    }
}

impl Drop for EnvSandboxGuard {
    fn drop(&mut self) {
        fn restore_var(key: &str, val: &Option<String>) {
            if let Some(v) = val {
                std::env::set_var(key, v);
            } else {
                std::env::remove_var(key);
            }
        }
        restore_var("FURPHY_DEV_WOWROOT", &self.orig_wowroot);
        restore_var("LOCALAPPDATA", &self.orig_localappdata);
        restore_var("FURPHY_TEST_WOW_RUNNING", &self.orig_wow_running);
        restore_var("FURPHY_TEST_CF_BASEURL", &self.orig_cf_baseurl);
        restore_var("FURPHY_TEST_WAGO_BASEURL", &self.orig_wago_baseurl);

        let _ = fs::remove_dir_all(&self.wow_root);
        let _ = fs::remove_dir_all(&self.local_app_data);
    }
}

fn build_zip_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut buf);
        let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, content) in files {
            zip.start_file(*name, options).unwrap();
            zip.write_all(content).unwrap();
        }
        zip.finish().unwrap();
    }
    buf.into_inner()
}

async fn spawn_mock_cf_server(zip_bytes: Vec<u8>) -> (String, tokio::sync::oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{}", addr);
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                res = listener.accept() => {
                    if let Ok((mut socket, _)) = res {
                        let data = zip_bytes.clone();
                        tokio::spawn(async move {
                            let mut buf = [0u8; 4096];
                            let n = match socket.read(&mut buf).await {
                                Ok(n) if n > 0 => n,
                                _ => return,
                            };
                            let req = String::from_utf8_lossy(&buf[..n]);
                            let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("");
                            if path.contains("/files?") {
                                let body = r#"{"data":[{"id":7002,"displayName":"Details 2.0.0","fileName":"details-2.0.zip","releaseType":1,"projectId":61288,"gameVersions":["11.0.2"],"gameVersionTypeIds":[517]}]}"#;
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                );
                                let _ = socket.write_all(resp.as_bytes()).await;
                            } else if path.ends_with("/download") {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    data.len()
                                );
                                let _ = socket.write_all(hdr.as_bytes()).await;
                                let _ = socket.write_all(&data).await;
                            } else {
                                let _ = socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                            }
                        });
                    }
                }
            }
        }
    });

    (base_url, shutdown_tx)
}

async fn spawn_mock_wago_adopted_server(
    redirected_zip: Vec<u8>,
    direct_zip: Vec<u8>,
) -> (String, tokio::sync::oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{}", addr);
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let server_base = base_url.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                res = listener.accept() => {
                    if let Ok((mut socket, _)) = res {
                        let base = server_base.clone();
                        let redir_data = redirected_zip.clone();
                        let dir_data = direct_zip.clone();
                        tokio::spawn(async move {
                            let mut buf = [0u8; 4096];
                            let n = match socket.read(&mut buf).await {
                                Ok(n) if n > 0 => n,
                                _ => return,
                            };
                            let req = String::from_utf8_lossy(&buf[..n]);
                            let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("");
                            let is_inertia = req.contains("X-Inertia") || req.contains("x-inertia");

                            if path == "/addons/vEGP24K1" {
                                // Simulate Wago redirecting opaque X-Wago-ID to canonical slug page.
                                let resp = format!(
                                    "HTTP/1.1 302 Found\r\nLocation: {}/addons/adopted-wago-addon\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                    base
                                );
                                let _ = socket.write_all(resp.as_bytes()).await;
                            } else if path == "/addons/adopted-wago-addon" {
                                let page_data = serde_json::json!({
                                    "version": "mock-wago-v1",
                                    "url": "/addons/adopted-wago-addon",
                                    "props": {
                                        "addon": { "id": "vEGP24K1", "slug": "adopted-wago-addon" }
                                    }
                                });
                                let html = format!(
                                    "<!DOCTYPE html><html><body><div id=\"app\" data-page='{}'></div></body></html>",
                                    page_data.to_string().replace('\'', "&#39;")
                                );
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    html.len(),
                                    html
                                );
                                let _ = socket.write_all(resp.as_bytes()).await;
                            } else if path.starts_with("/addons/adopted-wago-addon/versions") {
                                if is_inertia {
                                    let body = serde_json::json!({
                                        "props": {
                                            "releases": {
                                                "data": [
                                                    {
                                                        "id": "rel-wago-200",
                                                        "name": "Adopted Wago Addon",
                                                        "version": "2.0.0",
                                                        "stability": "stable",
                                                        "size": redir_data.len() as u64,
                                                        "url": format!("{}/download/adopted-wago.zip", base),
                                                        "supported_retail_patches": ["11.0.2"]
                                                    }
                                                ],
                                                "next_page_url": null
                                            }
                                        }
                                    })
                                    .to_string();
                                    let resp = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                        body.len(),
                                        body
                                    );
                                    let _ = socket.write_all(resp.as_bytes()).await;
                                } else {
                                    let html = r#"<!DOCTYPE html><html><body><div id="app" data-page="{&quot;version&quot;:&quot;mock-wago-v1&quot;}"></div></body></html>"#;
                                    let resp = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                        html.len(),
                                        html
                                    );
                                    let _ = socket.write_all(resp.as_bytes()).await;
                                }
                            } else if path.starts_with("/addons/DIRECT99/versions") {
                                // Direct-ID fallback: /addons/DIRECT99 returns 404, /versions serves directly.
                                if is_inertia {
                                    let body = serde_json::json!({
                                        "props": {
                                            "releases": {
                                                "data": [
                                                    {
                                                        "id": "rel-direct-300",
                                                        "name": "Direct Wago Addon",
                                                        "version": "3.0.0",
                                                        "stability": "stable",
                                                        "size": dir_data.len() as u64,
                                                        "url": format!("{}/download/direct-wago.zip", base),
                                                        "supported_retail_patches": ["11.0.2"]
                                                    }
                                                ],
                                                "next_page_url": null
                                            }
                                        }
                                    })
                                    .to_string();
                                    let resp = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                        body.len(),
                                        body
                                    );
                                    let _ = socket.write_all(resp.as_bytes()).await;
                                } else {
                                    let html = r#"<!DOCTYPE html><html><body><div id="app" data-page="{&quot;version&quot;:&quot;mock-wago-v1&quot;}"></div></body></html>"#;
                                    let resp = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                        html.len(),
                                        html
                                    );
                                    let _ = socket.write_all(resp.as_bytes()).await;
                                }
                            } else if path == "/download/adopted-wago.zip" {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    redir_data.len()
                                );
                                let _ = socket.write_all(hdr.as_bytes()).await;
                                let _ = socket.write_all(&redir_data).await;
                            } else if path == "/download/direct-wago.zip" {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    dir_data.len()
                                );
                                let _ = socket.write_all(hdr.as_bytes()).await;
                                let _ = socket.write_all(&dir_data).await;
                            } else {
                                let _ = socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                            }
                        });
                    }
                }
            }
        }
    });

    (base_url, shutdown_tx)
}

#[cfg(windows)]
#[tokio::test]
async fn test_sync_succeeds_while_wow_runs_and_holds_unchanged_font_lock() {
    use std::os::windows::fs::OpenOptionsExt;

    let _env_lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = EnvSandboxGuard::new("locked_font_sync");
    std::env::set_var("FURPHY_TEST_WOW_RUNNING", "1");

    let addons_path = ctx.wow_root.join("_retail_").join("Interface").join("AddOns");
    let details_dir = addons_path.join("Details");
    let fonts_dir = details_dir.join("Fonts");
    fs::create_dir_all(&fonts_dir).unwrap();

    let font_bytes = b"TTF_BINARY_HEADER_SHARED_FONT_DATA_v1";
    let font_path = fonts_dir.join("MyFont.ttf");
    fs::write(&font_path, font_bytes).unwrap();
    fs::write(
        details_dir.join("Details.toc"),
        "## Interface: 110002\n## Title: Details\n## Version: 1.0.0\n",
    )
    .unwrap();
    fs::write(details_dir.join("Core.lua"), "print('v1.0.0')").unwrap();
    fs::write(details_dir.join("Legacy.lua"), "print('remove me')").unwrap();

    // Hold FILE_SHARE_READ handle on the font file, mirroring Wow.exe.
    let _wow_font_lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&font_path)
        .expect("Failed locking font file");

    let new_zip = build_zip_bytes(&[
        (
            "Details/Details.toc",
            b"## Interface: 110002\n## Title: Details\n## Version: 2.0.0\n",
        ),
        ("Details/Core.lua", b"print('v2.0.0 updated while WoW runs')"),
        ("Details/Added.lua", b"print('new module')"),
        ("Details/Fonts/MyFont.ttf", font_bytes),
    ]);

    let (cf_base_url, _shutdown) = spawn_mock_cf_server(new_zip).await;
    std::env::set_var("FURPHY_TEST_CF_BASEURL", &cf_base_url);

    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(INITIAL_SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO flavours (id, folder, label, installed, client_build, client_interface, update_mode) \
         VALUES ('retail', '_retail_', 'Retail', 1, '11.0.2', '110002', 'auto')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO addons (id, flavour, name, source, project_id, version, file_id, file_name, installed_at, adopted, auto_update) \
         VALUES ('addon-details', 'retail', 'Details', 'curseforge', 61288, '1.0.0', '7001', 'details-1.0.zip', '2026-11-01T00:00:00Z', 0, 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO addon_folders (flavour, folder, addon_id) VALUES ('retail', 'Details', 'addon-details')",
        [],
    )
    .unwrap();

    let policy = Arc::new(NetworkPolicy::default());
    let report = run_sync_for_flavour_with_options(
        &mut conn,
        &ctx.wow_root,
        "retail",
        "_retail_",
        &addons_path,
        &get_data_dir(),
        Some(110002),
        policy,
        None,
        None,
        false,
        SyncOrigin::Background,
        false,
        false,
        false,
    )
    .await
    .expect("Background sync with locked unchanged font should succeed");

    assert_eq!(report.updated, 1, "Expected Details to update: {:?}", report.results);
    assert_eq!(report.failed, 0);
    assert!(report.reload_needed, "Sync while WoW runs must flag reload_needed");

    assert_eq!(
        fs::read_to_string(details_dir.join("Core.lua")).unwrap(),
        "print('v2.0.0 updated while WoW runs')"
    );
    assert!(details_dir.join("Added.lua").is_file());
    assert!(!details_dir.join("Legacy.lua").exists());
    assert_eq!(fs::read(&font_path).unwrap(), font_bytes);

    let integrity = verify_addon_integrity(&conn, &addons_path, "addon-details").unwrap();
    assert_eq!(integrity.status, IntegrityStatus::Clean);
}

#[tokio::test]
async fn test_adopted_wago_addons_check_and_background_update_by_wago_id() {
    let _env_lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = EnvSandboxGuard::new("adopted_wago");
    std::env::set_var("FURPHY_TEST_WOW_RUNNING", "1");

    let addons_path = ctx.wow_root.join("_retail_").join("Interface").join("AddOns");

    // Addon 1: resolves X-Wago-ID -> canonical slug via redirect/Inertia.
    let dir1 = addons_path.join("AdoptedWago");
    fs::create_dir_all(&dir1).unwrap();
    fs::write(
        dir1.join("AdoptedWago.toc"),
        "## Interface: 110002\n## Title: Adopted Wago Addon\n## Version: 1.0.0\n## X-Wago-ID: vEGP24K1\n",
    )
    .unwrap();
    fs::write(dir1.join("Core.lua"), "print('old wago 1.0')").unwrap();

    // Addon 2: direct X-Wago-ID /versions fallback when /addons/{id} returns 404.
    let dir2 = addons_path.join("DirectWago");
    fs::create_dir_all(&dir2).unwrap();
    fs::write(
        dir2.join("DirectWago.toc"),
        "## Interface: 110002\n## Title: Direct Wago Addon\n## Version: 1.0.0\n## X-Wago-ID: DIRECT99\n",
    )
    .unwrap();
    fs::write(dir2.join("Core.lua"), "print('old direct 1.0')").unwrap();

    let redir_zip = build_zip_bytes(&[
        (
            "AdoptedWago/AdoptedWago.toc",
            b"## Interface: 110002\n## Title: Adopted Wago Addon\n## Version: 2.0.0\n## X-Wago-ID: vEGP24K1\n",
        ),
        ("AdoptedWago/Core.lua", b"print('updated wago 2.0')"),
    ]);
    let direct_zip = build_zip_bytes(&[
        (
            "DirectWago/DirectWago.toc",
            b"## Interface: 110002\n## Title: Direct Wago Addon\n## Version: 3.0.0\n## X-Wago-ID: DIRECT99\n",
        ),
        ("DirectWago/Core.lua", b"print('updated direct 3.0')"),
    ]);

    let (wago_base, _shutdown) = spawn_mock_wago_adopted_server(redir_zip, direct_zip).await;
    std::env::set_var("FURPHY_TEST_WAGO_BASEURL", &wago_base);

    let db_path = get_db_path();
    let mut conn = open_connection(&db_path).unwrap();
    conn.execute_batch(INITIAL_SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO flavours (id, folder, label, installed, client_build, client_interface, update_mode) \
         VALUES ('retail', '_retail_', 'Retail', 1, '11.0.2', '110002', 'auto')",
        [],
    )
    .unwrap();

    // Scan and adopt both untracked Wago addons (leaves wago_slug = NULL, wago_id populated).
    let candidates = scan_untracked_addons(&conn, &addons_path, "retail", Some(110002)).unwrap();
    assert_eq!(candidates.len(), 2);
    for cand in &candidates {
        assert_eq!(cand.source.as_deref(), Some("wago"));
        assert!(cand.wago_id.is_some());
        adopt_candidate_group(&mut conn, "retail", cand).unwrap();
    }

    let policy = Arc::new(NetworkPolicy::default());

    // 1. Check must detect updates for both adopted Wago addons and cache canonical slug.
    let check_report = run_check_for_flavour(&mut conn, "retail", Some(110002), policy.clone(), None)
        .await
        .expect("check must succeed for adopted Wago addons");
    assert_eq!(check_report.would_update_count, 2, "Outcomes: {:?}", check_report.outcomes);
    assert_eq!(check_report.failed_count, 0);

    let cached_slug: Option<String> = conn
        .query_row(
            "SELECT wago_slug FROM addons WHERE wago_id = 'vEGP24K1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cached_slug.as_deref(), Some("adopted-wago-addon"));

    // Clear cached slug to also exercise sync's own wago_id resolution path.
    conn.execute("UPDATE addons SET wago_slug = NULL WHERE wago_id = 'vEGP24K1'", [])
        .unwrap();

    // 2. Background sync while WoW runs must update both adopted Wago addons.
    let sync_report = run_sync_for_flavour_with_options(
        &mut conn,
        &ctx.wow_root,
        "retail",
        "_retail_",
        &addons_path,
        &get_data_dir(),
        Some(110002),
        policy,
        None,
        None,
        false,
        SyncOrigin::Background,
        false,
        false,
        false,
    )
    .await
    .expect("Background sync must succeed for adopted Wago addons");

    assert_eq!(sync_report.updated, 2, "Results: {:?}", sync_report.results);
    assert_eq!(sync_report.failed, 0);
    assert!(sync_report.reload_needed);

    assert_eq!(fs::read_to_string(dir1.join("Core.lua")).unwrap(), "print('updated wago 2.0')");
    assert_eq!(fs::read_to_string(dir2.join("Core.lua")).unwrap(), "print('updated direct 3.0')");

    let slug_after_sync: Option<String> = conn
        .query_row(
            "SELECT wago_slug FROM addons WHERE wago_id = 'vEGP24K1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(slug_after_sync.as_deref(), Some("adopted-wago-addon"));
}

#[test]
fn test_delete_untracked_allowed_while_wow_runs_but_wtf_restore_stays_refused() {
    let _env_lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = EnvSandboxGuard::new("untracked_and_wtf_wow_running");
    std::env::set_var("FURPHY_TEST_WOW_RUNNING", "1");

    let addons_path = ctx.wow_root.join("_retail_").join("Interface").join("AddOns");
    let sv_dir = ctx
        .wow_root
        .join("_retail_")
        .join("WTF")
        .join("Account")
        .join("ACC1")
        .join("SavedVariables");

    let db_path = get_db_path();
    let conn = open_connection(&db_path).unwrap();
    conn.execute_batch(INITIAL_SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO flavours (id, folder, label, installed) VALUES ('retail', '_retail_', 'Retail', 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO addons (id, flavour, name) VALUES ('addon-1', 'retail', 'TestAddon')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO addon_folders (flavour, folder, addon_id) VALUES ('retail', 'TestAddon', 'addon-1')",
        [],
    )
    .unwrap();

    // 1. Untracked addon deletion must succeed while WoW is running (ADR-309).
    let untracked_dir = addons_path.join("StaleUntracked");
    fs::create_dir_all(&untracked_dir).unwrap();
    fs::write(untracked_dir.join("StaleUntracked.toc"), "## Title: Stale\n").unwrap();

    delete_untracked_addon("retail".to_string(), vec!["StaleUntracked".to_string()])
        .expect("delete_untracked_addon must succeed while WoW runs");
    assert!(!untracked_dir.exists());

    // 2. Per-addon WTF snapshot restore MUST remain refused while WoW runs (ADR-314).
    fs::write(sv_dir.join("TestAddon.lua"), "TestAddonDB = { ok = true }").unwrap();
    let data_dir = get_data_dir();
    let snap_id = take_wtf_snapshot(
        &conn,
        &ctx.wow_root,
        "_retail_",
        "addon-1",
        &["TestAddon".to_string()],
        &data_dir,
        "pre-update",
    )
    .unwrap()
    .expect("Expected WTF snapshot");

    let snap_restore = restore_wtf_snapshot(&conn, &ctx.wow_root, "_retail_", &snap_id, &data_dir);
    assert!(snap_restore.is_err(), "Per-addon WTF restore must be refused while WoW runs");
    assert!(snap_restore.unwrap_err().contains("World of Warcraft is running"));

    // 3. Whole-WTF restore MUST remain refused while WoW runs (ADR-314).
    let backup = backup_whole_wtf(&conn, &ctx.wow_root, "_retail_", "retail", &data_dir, None, 5).unwrap();
    let whole_restore = restore_whole_wtf(&conn, &ctx.wow_root, "_retail_", "retail", &backup.id, &data_dir);
    assert!(whole_restore.is_err(), "Whole-WTF restore must be refused while WoW runs");
    assert!(whole_restore.unwrap_err().contains("World of Warcraft is running"));

    // Sanity check unused params import isn't flagged if omitted.
    let _cnt: i64 = conn
        .query_row("SELECT COUNT(*) FROM addons WHERE id = ?1", params!["addon-1"], |r| r.get(0))
        .unwrap();
}
