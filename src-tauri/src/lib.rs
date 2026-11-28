pub mod cli;
pub mod commands;
pub mod db;
pub mod engine;
pub mod jobs;
pub mod logging;
pub mod net;
pub mod paths;
pub mod system;
pub mod update;

use std::path::PathBuf;
use crate::engine::swap::restore_interrupted_folder_swaps;
use crate::jobs::runner::JobRunner;

pub fn init_app(override_import_path: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    // 1. Check dev guard and detect WoW root
    let wow_root_res = paths::detect_wow_root(None);
    if let Err(e) = &wow_root_res {
        eprintln!("[ERROR] WoW detection failed: {}", e);
        if paths::is_dev() {
            // Live-PC safety: dev builds refuse to start without FURPHY_DEV_WOWROOT
            panic!("{}", e);
        }
    }

    // 2. Open DB and run migrations
    let db_path = paths::get_db_path();
    let mut conn = db::open_connection(&db_path)?;
    db::migrate::run_migrations(&mut conn)?;
    net::ip_mode::init_from_settings(&conn);

    // 3. Crash recovery: recover interrupted folder swaps & sync installed flavours
    let installed = engine::flavours::detect_all_installed_flavours(&conn, wow_root_res.as_deref().ok());
    for flv in &installed {
        restore_interrupted_folder_swaps(&flv.addons_path);
    }
    let _ = engine::flavours::sync_installed_flavours_to_db(&mut conn, &installed);
    let _ = JobRunner::recover_unfinished_jobs(&conn);

    // 4. Import from v1 if requested or if v1 folder exists
    let v1_dir = if let Some(path) = override_import_path {
        Some(path)
    } else if let Ok(ref root) = wow_root_res {
        let default_v1 = paths::get_v1_sync_folder(root);
        if default_v1.exists() {
            Some(default_v1)
        } else {
            None
        }
    } else {
        None
    };

    if let Some(v1_path) = v1_dir {
        let v2_data_dir = paths::get_data_dir();
        match db::import_v1::import_from_v1(&mut conn, &v1_path, &v2_data_dir, false) {
            Ok(summary) => {
                if !summary.already_imported {
                    logging::append_app_log("INFO", &format!(
                        "Imported from v1: {} addons, {} flavours, {} backups copied",
                        summary.addons_imported, summary.flavours_imported, summary.backups_copied
                    ));
                    // Section 5.2: First run of v2 on a PC that has v1
                    system::retire_v1::retire_v1_blocking(system::retire_v1::RetireOptions {
                        custom_v1_path: Some(v1_path.clone()),
                        ..Default::default()
                    });
                }
            }
            Err(e) => {
                logging::append_app_log("ERROR", &format!("Import from v1 failed: {}", e));
            }
        }
        match db::import_v1::reimport_if_first_import_was_empty(&mut conn, &v1_path, &v2_data_dir) {
            Ok(db::import_v1::ReimportOutcome::Imported(summary)) => {
                logging::append_app_log("INFO", &format!(
                    "Re-imported v1 data after an empty first import: {} addons, {} flavours",
                    summary.addons_imported, summary.flavours_imported
                ));
                system::retire_v1::retire_v1_blocking(system::retire_v1::RetireOptions {
                    custom_v1_path: Some(v1_path.clone()),
                    ..Default::default()
                });
            }
            Ok(_) => {}
            Err(e) => {
                logging::append_app_log("ERROR", &format!("Re-import from v1 failed: {}", e));
            }
        }
    }

    Ok(())
}

pub fn run() {
    let args: Vec<String> = std::env::args().collect();

    // Release gate: reaching this point proves every non-delay-loaded DLL import resolved.
    if args.iter().any(|a| a == "--loader-check") {
        println!("furphy-addon-manager {} loader-ok", env!("CARGO_PKG_VERSION"));
        std::process::exit(0);
    }

    let current_exe = std::env::current_exe().unwrap_or_default();
    let exe_name = current_exe
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_lowercase();
    let is_setup_exe = exe_name.contains("setup");

    // Check for installation lifecycle arguments before init_app
    let is_silent = args.iter().any(|a| a.eq_ignore_ascii_case("/S") || a == "--silent");
    let is_uninstall = args.iter().any(|a| a == "--uninstall");
    let is_install = !is_uninstall && (is_setup_exe || args.iter().any(|a| a == "--install") || is_silent);

    if is_install {
        let relaunch_tray = args.iter().any(|a| a == "--relaunch-tray");
        if let Err(e) = system::setup::run_install(is_silent, relaunch_tray, None) {
            logging::append_app_log("ERROR", &format!("Installation failed: {}", e));
            eprintln!("[FATAL] Installation failed: {}", e);
            if !is_silent {
                system::setup::show_setup_message(
                    &format!(
                        "Furphy could not be installed.\n\n{}\n\nDetails are in the log file:\n{}",
                        e,
                        logging::get_app_log_path().display()
                    ),
                    system::setup::SetupMessageKind::Error,
                );
            }
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    if is_uninstall {
        if let Err(e) = system::setup::run_uninstall(is_silent, None) {
            logging::append_app_log("ERROR", &format!("Uninstallation failed: {}", e));
            eprintln!("[FATAL] Uninstallation failed: {}", e);
            if !is_silent {
                system::setup::show_setup_message(
                    &format!(
                        "Furphy could not be uninstalled.\n\n{}\n\nDetails are in the log file:\n{}",
                        e,
                        logging::get_app_log_path().display()
                    ),
                    system::setup::SetupMessageKind::Error,
                );
            }
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    let mut import_arg: Option<PathBuf> = None;
    for i in 0..args.len() {
        if args[i] == "--import-v1" && i + 1 < args.len() {
            import_arg = Some(PathBuf::from(&args[i + 1]));
        }
    }

    let is_cli = cli::is_cli_command(&args);
    let is_stateless_cli = args
        .iter()
        .any(|a| a == "--sign-file" || a == "--tray-selftest" || a == "--protocol");

    // ADR-320 #4: Activate existing GUI instance BEFORE init_app / recover_unfinished_jobs
    // so a second GUI launch never corrupts an active job or folder swap in the running instance.
    if !is_cli && system::single_instance::try_activate_existing_instance(&args) {
        std::process::exit(0);
    }

    let _single_instance_guard = if !is_cli && !is_stateless_cli {
        match system::window::acquire_single_instance_mutex() {
            Ok(Some(guard)) => Some(guard),
            Ok(None) => {
                // Another instance already owns the mutex (it may still be starting up its pipe).
                let mut activated = false;
                for _ in 0..25 {
                    if system::single_instance::try_activate_existing_instance(&args) {
                        activated = true;
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                if !activated && !args.iter().any(|a| a == "--tray") {
                    let _ = system::window::activate_existing_instance();
                }
                std::process::exit(0);
            }
            Err(_) => None,
        }
    } else {
        None
    };

    if !is_stateless_cli {
        if let Err(e) = init_app(import_arg) {
            eprintln!("[FATAL] App initialization failed: {}", e);
            if paths::is_dev() {
                panic!("Dev startup aborted: {}", e);
            }
            std::process::exit(2);
        }
    }

    // Handle CLI arguments
    if is_cli {
        let rt = tokio::runtime::Runtime::new().expect("Failed creating Tokio runtime");
        match rt.block_on(cli::handle_cli_args(&args)) {
            Ok(true) => {
                // CLI command completed
                std::process::exit(0);
            }
            Err(code) => {
                std::process::exit(code);
            }
            Ok(false) => {}
        }
    }

    let mut context = tauri::generate_context!();
    if paths::is_dev() {
        context.config_mut().identifier = "krenzcreative.furphy.addonmanager.dev".to_string();
        context.config_mut().product_name = Some("Furphy Dev".to_string());
    }

    use tauri::{Emitter, Manager};

    let build_result = tauri::Builder::default()
        .setup(|app| {
            // Initialize Scheduler, Policy, Runner and Tray
            let policy = std::sync::Arc::new(net::policy::NetworkPolicy::default());
            let db_path = paths::get_db_path();
            if let Ok(conn) = db::open_connection(&db_path) {
                policy.load_fallback_from_db(&conn);
            }
            let runner = std::sync::Arc::new(jobs::runner::JobRunner::new(policy.clone()));
            let event_handle = app.handle().clone();
            runner.set_event_sink(std::sync::Arc::new(move |ev, payload| {
                let _ = event_handle.emit(ev, payload);
            }));
            let initial_state = {
                if let Ok(conn) = db::open_connection(&db_path) {
                    system::schedule::Scheduler::load_persisted_tray_state(&conn).unwrap_or_default()
                } else {
                    system::tray_status::TrayStateSnapshot::default()
                }
            };
            let scheduler = std::sync::Arc::new(
                system::schedule::Scheduler::new(runner.clone(), initial_state)
                    .with_window_probe({
                        let handle = app.handle().clone();
                        move || {
                            handle
                                .get_webview_window("main")
                                .map(|w| {
                                    w.is_visible().unwrap_or(false)
                                        && !w.is_minimized().unwrap_or(false)
                                })
                                .unwrap_or(false)
                        }
                    })
                    .with_tray_updater({
                        let tray_handle = app.handle().clone();
                        move |snapshot| {
                            system::tray::update_tray_display(&tray_handle, snapshot);
                        }
                    }),
            );
            system::schedule::register_live_scheduler(&scheduler);
            system::single_instance::start_single_instance_listener(app.handle().clone());
            if let Err(e) = system::tray::setup_tray(app.handle(), scheduler.clone()) {
                logging::append_app_log("ERROR", &format!("setup_tray failed: {}", e));
                eprintln!("[ERROR] setup_tray failed: {}", e);
            } else {
                logging::append_app_log("INFO", "setup_tray succeeded");
            }
            scheduler.clone().start_background_loop();
            let wago_session = std::sync::Arc::new(net::wago::WagoSession::new());
            app.manage(policy);
            app.manage(runner);
            app.manage(scheduler);
            app.manage(wago_session);

            if !std::env::args().any(|a| a == "--tray") {
                system::window::open_main_window_on_startup(app.handle());
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" {
                match event {
                    tauri::WindowEvent::CloseRequested { .. } => {
                        system::window::save_current_window_bounds(window);
                        system::window::set_main_window_closing(true);
                    }
                    tauri::WindowEvent::Destroyed => {
                        system::window::set_main_window_closing(false);
                    }
                    _ => {}
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::addons::get_addons,
            commands::addons::get_flavours,
            commands::addons::get_app_info,
            commands::addons::get_state,
            commands::addons::set_ignore,
            commands::addons::unpin,
            commands::addons::pin_version,
            commands::addons::list_files,
            commands::addons::scan_untracked,
            commands::addons::delete_untracked_folder,
            commands::addons::delete_untracked_addon,
            commands::addons::ignore_untracked_addon,
            commands::addons::unignore_untracked_folder,
            commands::addons::list_ignored_untracked,
            commands::addons::ignore_dependency,
            commands::addons::unignore_dependency,
            commands::addons::adopt_untracked,
            commands::addons::adopt_all_untracked,
            commands::addons::list_not_built_for_patch,
            commands::addons::install_dependencies,
            commands::jobs::start_job,
            commands::jobs::list_jobs,
            commands::jobs::get_job,
            commands::jobs::get_job_queue_status,
            commands::wtf::list_wtf_snapshots,
            commands::wtf::preview_wtf_restore,
            commands::wtf::restore_wtf_snapshot,
            commands::open::open_target,
            commands::settings::get_settings,
            commands::settings::update_settings,
            commands::settings::set_flavour_install_path,
            commands::settings::reset_flavour_install_path,
            commands::settings::export_list,
            commands::settings::import_list,
            commands::settings::run_diagnostics,
            commands::settings::list_migration_backups,
            commands::settings::delete_migration_backups,
            commands::settings::quit_app,
            commands::settings::set_window_theme,
            commands::settings::app_update_check,
            commands::settings::app_update_install,
            commands::settings::app_update_status,
            commands::browse::wago_search,
            commands::browse::wago_categories,
            commands::browse::wago_addon,
            commands::browse::cf_browse,
            commands::browse::cf_enrich,
            commands::system::autostart_enable,
            commands::system::autostart_disable,
            commands::system::autostart_status,
            commands::system::protocol_register,
            commands::system::protocol_unregister,
            commands::system::protocol_status,
            commands::system::get_tray_status,
            commands::system::tray_status,
            commands::system::set_background_updates,
            commands::system::is_game_active,
            commands::update_control::hold_ignore_for_build,
            commands::update_control::set_release_channel,
            commands::update_control::set_auto_update,
            commands::update_control::set_update_mode,
            commands::update_control::get_update_modes,
            commands::integrity::show_addon_folder,
            commands::integrity::integrity_report,
            commands::activity::list_activity,
            commands::activity::clear_activity,
            commands::wtf_full::wtf_backups_list,
            commands::wtf_full::wtf_restore_preview,
            commands::wtf_full::wtf_backup_delete,
            commands::groups::set_favourite,
            commands::groups::list_groups,
            commands::groups::create_group,
            commands::groups::rename_group,
            commands::groups::delete_group,
            commands::groups::set_addon_group,
            commands::tukui::tukui_addons,
            commands::battlenet::detect_battlenet_installs,
        ])
        .build(context);

    match build_result {
        Ok(app) => {
            app.run(|_app_handle, event| {
                if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
                    if system::window::should_prevent_exit(code, system::window::is_app_exit_allowed()) {
                        api.prevent_exit();
                    }
                }
            });
        }
        Err(e) => {
            logging::append_app_log("ERROR", &format!("Tauri failed to run: {}", e));
            let mut text = format!("Furphy could not start.\n\n{}", e);
            if system::setup::webview2_runtime_version().is_none() {
                text.push_str(
                    "\n\nThe Microsoft Edge WebView2 Runtime does not appear to be installed. Install it from https://go.microsoft.com/fwlink/p/?LinkId=2124703 and start Furphy again.",
                );
            }
            text.push_str(&format!("\n\nDetails are in the log file:\n{}", logging::get_app_log_path().display()));
            system::setup::show_message("Furphy Addon Manager", &text, system::setup::SetupMessageKind::Error);
            std::process::exit(3);
        }
    }
}
