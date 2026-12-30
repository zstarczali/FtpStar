mod ai;
mod ollama;
pub mod adf;
pub mod agon;
pub mod archive;
pub mod cbm;
pub mod diskimg;
mod claude_cli;
pub mod commands;
pub mod conn;
pub mod discover;
pub mod ftp;
pub mod gdrive;
pub mod hdf;
pub mod image;
pub mod local;
pub mod next;
pub mod nextsd;
pub mod onedrive;
pub mod s3;
pub mod settings;
pub mod smb;
mod srvsvc;
pub mod sftp;
pub mod thumb;
pub mod ultimate;
mod update;
mod usage;
pub mod vhd;
pub mod xfer;

use commands::AppState;
use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    // macOS: only the application menu and Edit (needed for Cmd+C/V in fields)
    #[cfg(target_os = "macos")]
    let builder = builder.enable_macos_default_menu(false).menu(|app| {
        use tauri::menu::{Menu, PredefinedMenuItem as P, Submenu};
        let app_menu = Submenu::with_items(app, "FileStar", true, &[
            &P::hide(app, None)?,
            &P::hide_others(app, None)?,
            &P::show_all(app, None)?,
            &P::separator(app)?,
            &P::quit(app, None)?,
        ])?;
        let edit = Submenu::with_items(app, "Edit", true, &[
            &P::undo(app, None)?,
            &P::redo(app, None)?,
            &P::separator(app)?,
            &P::cut(app, None)?,
            &P::copy(app, None)?,
            &P::paste(app, None)?,
            &P::select_all(app, None)?,
        ])?;
        Menu::with_items(app, &[&app_menu, &edit])
    });
    builder
        // a second start (a disk image double-clicked while FileStar runs) hands
        // its files to this instance instead of opening another FileStar
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            // an upload from GitStar, or disk images to open (never both: a .d64 to upload is not opened)
            match commands::upload_request(args.clone()) {
                Some(req) => commands::request_upload(app, req),
                None => commands::open_files(app, commands::disk_images(args.into_iter().skip(1))),
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(commands::window_state_flags())
                .with_denylist(&["splashscreen"])
                .build(),
        )
        .setup(|app| {
            commands::mark_start();
            match commands::upload_request(std::env::args()) {
                Some(req) => commands::request_upload(app.handle(), req),
                None => commands::open_files(app.handle(), commands::disk_images(std::env::args().skip(1))),
            }
            let dir = app.path().app_config_dir().unwrap_or_else(|_| std::env::temp_dir().join("FileStar"));
            usage::init(app.handle().clone(), dir.clone());
            app.manage(AppState::new(settings::Store::load(dir)));
            // the windows are created only now, so their first calls find the state
            for label in ["splashscreen", "main"] {
                if let Err(e) = commands::create_window(app.handle(), label) {
                    eprintln!("FileStar: could not create the {label} window: {e}");
                }
            }
            // fallback: never leave the user with only the splash
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(8));
                commands::finish_splash(&handle);
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "splashscreen" && matches!(event, tauri::WindowEvent::Destroyed) {
                commands::finish_splash(window.app_handle());
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_settings,
            commands::save_settings,
            commands::get_sites,
            commands::save_sites,
            commands::app_info,
            commands::set_zoom,
            commands::ui_ready,
            commands::local_home,
            commands::local_list,
            commands::local_mkdir,
            commands::local_mkdirs,
            commands::local_remove,
            commands::local_rename,
            commands::local_copy,
            commands::archive_extract,
            commands::local_move,
            commands::clipboard_set_files,
            commands::local_stat,
            commands::local_walk,
            commands::temp_dir,
            commands::open_path,
            commands::reveal_path,
            commands::open_url,
            commands::connect,
            commands::disconnect,
            commands::remote_list,
            commands::remote_walk,
            commands::remote_mkdir,
            commands::remote_remove,
            commands::remote_rename,
            commands::ultimate,
            commands::cbm_dir_read,
            commands::cbm_dir_write,
            commands::cbm_create,
            commands::adf_info,
            commands::adf_info_path,
            commands::adf_create,
            commands::hdf_create,
            commands::cbm_dir_read_path,
            commands::cbm_dir_write_path,
            commands::take_open_files,
            commands::take_uploads,
            commands::transfer,
            commands::transfer_batch,
            commands::cancel_transfer,
            commands::onedrive_device_start,
            commands::onedrive_device_poll,
            commands::gdrive_sign_in,
            commands::smb_discover,
            commands::next_addresses,
            commands::next_cancel_wait,
            commands::next_save_kit,
            commands::agon_ports,
            commands::agon_save_kit,
            commands::agon_update,
            commands::agon_install_kit,
            commands::agon_copy,
            commands::agon_send,
            commands::agon_console,
            commands::agon_type,
            commands::agon_run,
            commands::agon_reset,
            commands::agon_key,
            commands::agon_running,
            commands::gdrive_sign_in_cancel,
            commands::clipboard_files,
            commands::clipboard_text,
            commands::local_thumb,
            commands::remote_thumb,
            commands::set_ui_language,
            commands::ai_folder,
            commands::ai_test,
            commands::ai_cancel,
            usage::ai_usage,
            ollama::ollama_models,
            usage::ai_usage_reset,
            update::check_for_update,
            update::download_and_install_update,
            update::update_server_check,
        ])
        .build(tauri::generate_context!())
        .expect("error while running FileStar")
        .run(|_app, _event| {
            // macOS hands double-clicked files to the running app as an event
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls } = _event {
                let paths = urls.into_iter().filter_map(|u| u.to_file_path().ok()).map(|p| p.display().to_string());
                commands::open_files(_app, commands::disk_images(paths));
            }
        });
}
