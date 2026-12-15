mod commands;

use tauri::{Emitter, Manager};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[allow(unused_mut)]
    let mut builder = tauri::Builder::default();
    // Dev-only MCP bridge for tauri-dev screenshots/automation. Debug builds only;
    // binds 127.0.0.1 (never 0.0.0.0) so release/other local processes cannot reach it.
    #[cfg(debug_assertions)]
    {
        builder = builder.plugin(tauri_plugin_mcp_bridge::init_with_config(
            tauri_plugin_mcp_bridge::Config::localhost_only(),
        ));
    }
    builder
        .manage(commands::player_webview::PlayerState::new())
        .manage(commands::pip::PipState::new())
        .manage(commands::downloads::DownloadsState::new())
        .manage(commands::discord::DiscordState::new())
        .manage(commands::updates::UpdateState::new())
        .manage(commands::local_media::LocalMediaState::new())
        .manage(commands::hianime::HianimeState::new())
        .manage(commands::hianime_server::HianimeServerState::new())
        .setup(|app| {
            let handle = app.handle().clone();
            // Block stats (M6-3): explicit loaded-once load at startup from
            // app_data/blockStats.json (copy-on-migration destination);
            // the store then owns debounced persistence for the process.
            if let Some(path) = commands::blockstats::block_stats_file(&handle) {
                handle.manage(commands::blockstats::BlockStatsStore::new(path));
            }
            // Gamepad gate (fix round): appdata JSON mirrored from the
            // Settings toggle; default true when missing/corrupt.
            if let Some(path) = commands::player_webview::gamepad_settings_file(&handle) {
                handle.manage(commands::player_webview::GamepadSettingsState::new(path));
            }
            if let Some(store) = commands::downloads::downloads_store_path(&handle) {
                let state = handle.state::<commands::downloads::DownloadsState>();
                let loaded = commands::downloads::load_store(&store);
                state.inner.lock().map(|mut g| g.downloads = loaded).ok();
            }
            {
                let handle2 = handle.clone();
                std::thread::spawn(move || {
                    // Mirror upstream index.js did-finish-load trigger: give
                    // the frontend ~3s to load, then ask it to run a
                    // scheduled backup if due (frontend performs the export
                    // and persists lastRun via the set command).
                    std::thread::sleep(std::time::Duration::from_secs(3));
                    if let Some(settings_path) =
                        commands::storage::scheduled_backup_settings_file(&handle2)
                    {
                        let settings =
                            commands::storage::load_scheduled_backup_settings(&settings_path);
                        if commands::storage::should_run_scheduled_backup(
                            &settings,
                            commands::storage::now_ms(),
                        ) {
                            if let Some(window) = handle2.get_webview_window("main") {
                                let _ = window.emit("scheduled-backup-requested", ());
                            }
                        }
                    }
                });
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            commands::downloads::handle_window_event(window, event);
        })
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .invoke_handler(tauri::generate_handler![
            commands::secrets::secure_get,
            commands::secrets::secure_set,
            commands::storage::get_cache_size,
            commands::storage::get_downloads_size,
            commands::storage::clear_app_cache,
            commands::storage::clear_watch_data,
            commands::storage::reset_app,
            commands::misc::get_app_version,
            commands::misc::get_platform,
            commands::blockstats::get_block_stats,
            commands::player_webview::player_open,
            commands::player_webview::player_set_bounds,
            commands::player_webview::player_close,
            commands::player_webview::player_control,
            commands::player_webview::set_gamepad_enabled,
            commands::pip::open_pip_window,
            commands::pip::close_pip_window,
            commands::storage::check_legacy_data,
            commands::storage::import_legacy_data,
            commands::downloads::check_downloader,
            commands::downloads::run_download,
            commands::downloads::get_downloads,
            commands::downloads::delete_download,
            commands::downloads::delete_all_downloads,
            commands::downloads::show_in_folder,
            commands::downloads::file_exists,
            commands::downloads::scan_directory,
            commands::downloads::get_video_duration,
            commands::downloads::respond_close,
            commands::external_player::open_path_at_time,
            commands::external_player::open_stream_external,
            commands::local_media::local_media_url,
            commands::hianime::resolve_hianime,
            commands::hianime::debug_hianime,
            commands::hianime_server::hianime_player_url,
            commands::subtitles::search_subtitles,
            commands::subtitles::get_subtitle_url,
            commands::subtitles::download_subtitles_for_file,
            commands::subtitles::delete_subtitle_file,
            commands::subtitles::wyzie_validate_key,
            commands::subtitles::prune_subtitle_paths,
            commands::storage::get_scheduled_backup_settings,
            commands::storage::set_scheduled_backup_settings,
            commands::storage::write_backup_file,
            commands::storage::read_backup_file,
            commands::discord::discord_rpc_set_enabled,
            commands::discord::discord_rpc_update_activity,
            commands::updates::detect_update_format,
            commands::updates::download_and_install_update,
            commands::updates::cancel_update,
            commands::updates::fetch_release_image,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
