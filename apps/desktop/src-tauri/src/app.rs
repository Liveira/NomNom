use crate::modules::downloads;
use crate::{
    actions, activity, archives, backup, browser, clipboard, colorpick, commands, events,
    filesearch, filetools, focus, folder_compare, folder_rules, game_mode, goals, hardware,
    integrations, launcher, memory, mini, mobile, mobile_mic, modules, monitor, notes,
    notifications, notifier, ocr, organizer, path_editor, pdftools, phone, pipe_server, qr, quick,
    recorder, reminders, rename, settings_io, shortcuts, shots, snippets, startup, state::AppState,
    storage, storage_cleanup, storage_history, storage_ops, storage_tools, subscriptions, toast,
    translate, tray, updater, wheel, windows,
};
use nomnom_core::{
    db::Db, module::ModuleRegistry, paths::Paths, settings::SettingsStore, tasks::TaskManager,
};
use nomnom_downloads::{DownloadManager, YtDlpBackend};
use nomnom_tools::Tools;
use std::sync::Arc;
use std::time::Instant;
use tauri::Manager;
use tauri::RunEvent;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};

fn init_logging(paths: &Paths) -> Option<WorkerGuard> {
    // The first run has no logs folder yet; the rolling appender wants it to exist.
    let _ = std::fs::create_dir_all(paths.logs_dir());
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("nomnom")
        .filename_suffix("log")
        .max_log_files(7)
        .build(paths.logs_dir())
        .ok()?;
    let (writer, guard) = tracing_appender::non_blocking(appender);
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    Some(guard)
}

fn wants_background(args: &[String]) -> bool {
    args.iter().any(|a| a == "--background")
}

fn wants_quick(args: &[String]) -> bool {
    args.iter().any(|a| a == "--quick")
}

pub fn run() {
    let started = Instant::now();
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--elevated-scan") {
        let pipe = args.get(pos + 1).map(String::as_str).unwrap_or("");
        let root = args.get(pos + 2).map(String::as_str).unwrap_or("");
        let opts = args.get(pos + 3).map(String::as_str).unwrap_or("{}");
        std::process::exit(nomnom_storage::elevate::run_elevated_helper(
            pipe, root, opts,
        ));
    }
    let background = wants_background(&args);

    let paths = Paths::resolve().expect("couldn't locate the user's known folders");
    let _ = std::fs::create_dir_all(&paths.data_dir);
    let _log_guard = init_logging(&paths);
    tracing::info!(background, "NOMNOM starting");

    let settings = Arc::new(SettingsStore::load(&paths.settings_file()).expect("settings"));
    // How the web view draws is decided before the first window exists.
    #[cfg(target_os = "linux")]
    crate::graphics::apply(&settings.get().general.renderer);
    let db = Arc::new(Db::open(&paths.db_file()).expect("database"));
    let mut registry = ModuleRegistry::new();
    modules::register_all(&mut registry);

    // Tasks run on Tauri's runtime so synchronous commands on the main thread can queue work.
    let tauri::async_runtime::RuntimeHandle::Tokio(runtime) = tauri::async_runtime::handle();
    let tasks = TaskManager::with_runtime(runtime);
    tasks.set_limit(
        "downloads",
        settings.get().downloads.max_concurrent as usize,
    );
    let tools = Tools::new(paths.tools_dir());
    let downloads = DownloadManager::new(
        Arc::new(YtDlpBackend::new(tools.clone())),
        tasks.clone(),
        db.clone(),
    );
    downloads.recover();

    let state = AppState {
        paths,
        settings: settings.clone(),
        db: db.clone(),
        tasks,
        modules: Arc::new(registry),
        tools,
        downloads,
        analysis_cache: Default::default(),
        quick: Default::default(),
        quick_shown: Default::default(),
        shortcuts_registered: Default::default(),
        shortcut_errors: Default::default(),
        custom_shortcuts: Default::default(),
        custom_errors: Default::default(),
        phone: Default::default(),
        mobile: Default::default(),
        rate_limiter: crate::browser::RateLimiter::new(),
        journal: nomnom_organizer::journal::Journal::new(db.clone()),
        organizer: Default::default(),
        filetools: Default::default(),
        storage: Default::default(),
        activity: Default::default(),
        shell_note: Default::default(),
        started,
    };

    // Command-line setup, used by the installer and for repairs. These run and exit; no window.
    if args.iter().any(|a| a == "--install-integrations") {
        let result = integrations::install_all(&state, args.iter().any(|a| a == "--defaults"));
        tracing::info!(ok = result.is_ok(), "install integrations");
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    if args.iter().any(|a| a == "--uninstall-integrations") {
        let result = integrations::uninstall_all(&state);
        tracing::info!(ok = result.is_ok(), "uninstall integrations");
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }

    let mut builder = tauri::Builder::default();
    // A test copy (debug build with its own data folder) runs next to the real app, so it must not
    // take the single-instance slot or forward to the real app.
    if !integrations::sandboxed() {
        // A second launch (shortcut, shell action, browser host) is forwarded to this instance.
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if let Some(action) = filetools::parse_shell_args(&argv) {
                filetools::handle_shell_action(app, action);
            } else if wants_quick(&argv) {
                quick::trigger(app);
            } else if !wants_background(&argv) {
                windows::open_main(app);
            }
        }));
    }
    let app = builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(state)
        .manage(updater::UpdateState::default())
        .manage(focus::FocusState::default())
        .manage(backup::BackupState::default())
        .manage(monitor::MonitorState::default())
        .invoke_handler(tauri::generate_handler![
            ocr::ocr_start,
            ocr::ocr_image,
            ocr::ocr_ready,
            ocr::ocr_cancel,
            ocr::ocr_run,
            startup::su_list,
            startup::su_set,
            phone::ph_status,
            phone::ph_start,
            phone::ph_stop,
            phone::ph_offer,
            phone::ph_unoffer,
            subscriptions::sub_list,
            subscriptions::sub_add,
            subscriptions::sub_remove,
            subscriptions::sub_toggle,
            subscriptions::sub_check_now,
            translate::tr_key_status,
            translate::tr_set_key,
            translate::tr_clear_key,
            translate::tr_languages,
            translate::tr_translate,
            translate::tr_popup_take,
            translate::tr_popup_ready,
            translate::tr_popup_close,
            translate::tr_popup_use,
            clipboard::cb_list,
            clipboard::cb_count,
            clipboard::cb_pin,
            clipboard::cb_delete,
            clipboard::cb_clear,
            clipboard::cb_use,
            clipboard::cb_ready,
            clipboard::cb_close,
            clipboard::cb_text,
            settings_io::settings_export,
            settings_io::settings_import,
            clipboard::links_clean,
            actions::ca_list,
            actions::ca_save,
            actions::ca_delete,
            actions::ca_run,
            path_editor::env_get,
            path_editor::env_apply,
            path_editor::env_restore,
            recorder::rec_status,
            recorder::rec_start_screen,
            recorder::rec_start_area,
            recorder::rec_stop,
            recorder::rec_folder,
            archives::ar_list,
            archives::ar_extract,
            archives::ar_create,
            archives::ar_cancel,
            folder_compare::cmp_scan,
            folder_compare::cmp_apply,
            qr::qr_make,
            qr::qr_wifi,
            qr::qr_save,
            qr::qr_read_screen,
            qr::qr_open,
            game_mode::gm_status,
            shots::sh_image,
            shots::sh_ready,
            shots::sh_cancel,
            shots::sh_pick,
            shots::sh_edit_image,
            shots::sh_editor_ready,
            shots::sh_close,
            shots::sh_copy,
            shots::sh_save,
            shots::sh_start,
            snippets::sn_list,
            snippets::sn_save,
            snippets::sn_delete,
            snippets::sn_preview,
            snippets::sn_use,
            hardware::hw_status,
            hardware::hw_disks,
            hardware::hw_alerts_on,
            filesearch::fs_search,
            folder_rules::fr_list,
            folder_rules::fr_save,
            folder_rules::fr_delete,
            folder_rules::fr_preview,
            folder_rules::fr_apply_existing,
            folder_rules::fr_log,
            folder_rules::fr_undo,
            folder_rules::fr_clear_log,
            colorpick::pk_image,
            colorpick::pk_ready,
            colorpick::pk_cancel,
            colorpick::pk_done,
            colorpick::mini_pick,
            mini::mini_clean_now,
            reminders::rm_preview,
            reminders::rm_add_text,
            reminders::rm_add_at,
            reminders::rm_list,
            reminders::rm_delete,
            reminders::rm_snooze,
            notifications::nf_list,
            notifications::nf_clear,
            notifications::nf_delete,
            notes::nt_list,
            notes::nt_save,
            notes::nt_pin,
            notes::nt_delete,
            launcher::lc_entries,
            launcher::lc_open,
            launcher::lc_open_path,
            launcher::lc_go,
            launcher::lc_take_pending_nav,
            launcher::lc_close,
            launcher::lc_ready,
            wheel::wh_context,
            wheel::wh_ready,
            wheel::wh_close,
            wheel::wh_run,
            wheel::wh_take_handoff,
            clipboard::cb_open,
            rename::rn_inspect,
            rename::rn_preview,
            rename::rn_apply,
            rename::rn_can_undo,
            rename::rn_undo,
            goals::goals_list,
            goals::goals_save,
            goals::goals_delete,
            goals::goals_report,
            goals::goals_this_week,
            toast::toast_take,
            toast::toast_layout,
            toast::toast_open,
            toast::toast_close,
            toast::toast_test,
            commands::list_modules,
            commands::get_settings,
            commands::update_settings,
            commands::list_tasks,
            commands::app_ready,
            commands::default_download_dir,
            commands::shortcuts_status,
            organizer::org_defaults,
            organizer::org_scan,
            organizer::org_execute,
            organizer::org_cancel,
            organizer::org_undo,
            organizer::org_history,
            filetools::ft_info,
            filetools::ft_inspect,
            filetools::ft_run,
            filetools::ft_cancel,
            filetools::ft_take_inbox,
            filetools::ft_open,
            storage::st_drives,
            storage::st_take_inbox,
            storage::st_scan_start,
            storage::st_scan_save,
            storage::st_scan_load,
            storage::st_scan_pause,
            storage::st_scan_resume,
            storage::st_scan_cancel,
            storage::st_rescan,
            storage::st_close,
            storage::st_sessions,
            storage::st_progress,
            storage::st_errors,
            storage::st_children,
            storage::st_node,
            storage::st_top_files,
            storage::st_top_folders,
            storage::st_stats,
            storage::st_paths,
            storage::st_treemap,
            storage_ops::st_op_plan,
            storage_ops::st_op_run,
            storage_ops::st_op_cancel,
            storage_ops::st_open,
            storage_tools::st_search,
            storage_tools::st_by_age,
            storage_tools::st_dupes_start,
            storage_tools::st_dupes_progress,
            storage_tools::st_dupes_groups,
            storage_tools::st_dupes_cancel,
            storage_tools::st_dupes_plan,
            storage_tools::st_rename_preview,
            storage_tools::st_rename_plan,
            storage_tools::st_export,
            storage_tools::st_export_paths,
            storage_history::st_snapshot_save,
            storage_history::st_snapshots,
            storage_history::st_snapshot_delete,
            storage_history::st_snapshot_compare,
            storage_history::st_export_comparison,
            storage_history::st_snapshot_trend,
            storage_history::st_schedule_status,
            storage_cleanup::st_cleanup_spots,
            pdftools::pdf_info,
            pdftools::pdf_merge,
            pdftools::pdf_split,
            downloads::dl_schedule,
            downloads::dl_scheduled,
            downloads::dl_unschedule,
            backup::bk_plans,
            backup::bk_save,
            backup::bk_delete,
            backup::bk_run,
            backup::bk_cancel,
            backup::bk_versions,
            backup::bk_tree,
            backup::bk_restore,
            backup::bk_verify,
            monitor::mon_snapshot,
            focus::focus_start,
            focus::focus_stop,
            focus::focus_status,
            updater::update_version,
            updater::update_known,
            updater::update_check,
            updater::update_install,
            activity::act_live,
            activity::act_overview,
            activity::act_app_detail,
            activity::act_update_app,
            activity::act_delete_app,
            integrations::integration_status,
            integrations::integration_repair,
            browser::browser_status,
            browser::browser_connect,
            browser::browser_disconnect,
            commands::set_shortcut,
            quick::quick_context,
            quick::quick_ready,
            quick::quick_close,
            downloads::dl_analyze,
            downloads::dl_default_choice,
            downloads::dl_enqueue,
            downloads::dl_list,
            downloads::dl_cancel,
            downloads::dl_pause,
            downloads::dl_resume,
            downloads::dl_retry,
            downloads::dl_remove,
            downloads::dl_clear_history,
            downloads::dl_open,
            downloads::tools_status,
            downloads::tools_install,
            downloads::tools_update_ytdlp,
            mobile::mob_tools_status,
            mobile::mob_install_tools,
            mobile::mob_devices,
            mobile::mob_pair_wifi,
            mobile::mob_connect_wifi,
            mobile::mob_disconnect_wifi,
            mobile::mob_enable_wifi,
            mobile::mob_wifi_discover,
            mobile::mob_wifi_autoconnect,
            mobile::mob_wifi_forget,
            mobile::mob_wifi_qr_start,
            mobile::mob_wifi_qr_stop,
            mobile::mob_snapshot,
            mobile::mob_media_action,
            mobile::mob_toggle_control,
            mobile::mob_set_sound_display,
            mobile::mob_mirror,
            mobile::mob_webcam,
            mobile::mob_audio_toggle,
            mobile::mob_continuity_camera,
            mobile::mob_screenshot,
            mobile::mob_send_files,
            mobile::mob_send_clipboard,
            mobile::mob_find_phone,
            mobile::mob_type_text,
            mobile::mob_keyevent,
            mobile::mob_notification_action,
            mobile::mob_messages,
            mobile::mob_send_sms,
            mobile::mob_calls,
            mobile::mob_dial,
            mobile::mob_photos,
            mobile::mob_photo_preview,
            mobile::mob_pull_photo,
            mobile::mob_delete_photo,
            mobile::mob_apps,
            mobile::mob_launch_app,
            mobile::mob_install_apk,
            mobile::mob_uninstall_app,
            mobile::mob_timeline,
            mobile::mob_clear_timeline,
            mobile::mob_deck_list,
            mobile::mob_deck_save,
            mobile::mob_deck_delete,
            mobile::mob_deck_run,
            mobile::mob_mic_toggle,
            mobile_mic::mob_mic_status,
            mobile_mic::mob_mic_start,
            mobile_mic::mob_mic_stop,
            mobile_mic::mob_mic_tune,
            mobile_mic::mob_mic_install_driver,
            mobile_mic::mob_mic_open_sound,
            mobile::mob_record_toggle,
            mobile::mob_swipe,
            mobile::mob_pull_photos,
            mobile::mob_app_action,
            mobile::mob_fs_list,
            mobile::mob_fs_push,
            mobile::mob_fs_pull,
            mobile::mob_fs_mkdir,
            mobile::mob_fs_rename,
            mobile::mob_fs_delete,
            mobile::mob_system_info,
            mobile::mob_set_tweak,
            mobile::mob_power,
            mobile::mob_shell,
            mobile::mob_logcat,
            mobile::mob_logcat_clear,
            mobile::mob_tunnels_list,
            mobile::mob_tunnel_add,
            mobile::mob_tunnel_remove,
            mobile::mob_cameras,
            mobile::mob_webcam_pro,
            mobile::mob_usb_webcam,
            mobile::mob_launch_obs,
            mobile::mob_displays,
            mobile::mob_contacts,
            mobile::mob_export_contacts,
        ])
        .setup(move |app| {
            tray::create(app.handle())?;
            events::spawn_forwarder(app.handle().clone());
            notifier::spawn(app.handle().clone());
            shortcuts::register_all(app.handle());
            shortcuts::sync_custom(app.handle());
            reminders::spawn(app.handle().clone());
            folder_rules::spawn(app.handle().clone());
            hardware::spawn(app.handle().clone());
            game_mode::spawn(app.handle().clone());
            #[cfg(windows)]
            filesearch::spawn_idle_watch();
            #[cfg(windows)]
            mini::spawn(app.handle().clone());
            browser::write_integration(&app.state::<AppState>());
            pipe_server::spawn(app.handle().clone());
            quick::apply_keep_ready(app.handle());
            organizer::recover_at_startup(&app.state::<AppState>().journal);
            organizer::apply_auto(app.handle());
            storage_history::spawn(app.handle().clone());
            activity::spawn(app.handle().clone());
            goals::spawn(app.handle().clone());
            clipboard::spawn(app.handle().clone());
            subscriptions::spawn(app.handle().clone());
            phone::spawn(app.handle().clone());
            updater::spawn(app.handle().clone());
            focus::spawn(app.handle().clone());
            memory::spawn(app.handle().clone());
            backup::spawn_scheduler(app.handle().clone());
            monitor::spawn_tray(app.handle().clone());
            downloads::spawn_scheduler(app.handle().clone());
            downloads::apply_subtitles(&app.state::<AppState>());
            if let Some(action) = filetools::parse_shell_args(&args) {
                filetools::handle_shell_action(app.handle(), action);
            } else if wants_quick(&args) {
                quick::trigger(app.handle());
            } else if !background {
                windows::open_main_at_startup(app.handle());
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to build NOMNOM");

    app.run(move |app, event| match event {
        // Closing the last window destroys it. Keep the process alive in the tray if allowed.
        RunEvent::ExitRequested { api, code, .. } => {
            if code.is_none() && settings.get().general.close_to_tray {
                api.prevent_exit();
            }
        }
        RunEvent::Exit => {
            recorder::shutdown();
            app.state::<AppState>().mobile.shutdown();
            activity::flush_on_exit(app);
        }
        _ => {}
    });
}
