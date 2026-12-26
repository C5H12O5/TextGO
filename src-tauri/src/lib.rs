mod commands;
mod error;
mod handlers;
mod input;
mod platform;

use clipboard_rs::ClipboardContext;
use commands::*;
use fern::colors::ColoredLevelConfig;
use handlers::handle_keyboard_event;
use log::LevelFilter;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use tauri::{App, AppHandle, Emitter, Manager, RunEvent, WebviewWindow, WindowEvent};
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_log::{Target, TargetKind};
use tauri_plugin_store::StoreExt;

// settings store filename
pub const SETTINGS_STORE: &str = ".settings.dat";

// global app handle storage
pub static APP_HANDLE: LazyLock<Mutex<Option<AppHandle>>> = LazyLock::new(|| Mutex::new(None));

// global shortcut paused state
pub static SHORTCUT_PAUSED: AtomicBool = AtomicBool::new(false);

// number of active shortcut suspension guards
pub static SHORTCUT_SUSPEND: AtomicUsize = AtomicUsize::new(0);

// global I-beam cursor check state
pub static IBEAM_CURSOR: AtomicBool = AtomicBool::new(true);

// global long press enabled state
pub static LONG_PRESS: AtomicBool = AtomicBool::new(false);

// global long press duration threshold
pub static LONG_PRESS_DURATION: AtomicU64 = AtomicU64::new(2000);

// global triple click registration state
pub static TRIPLE_CLICK_REGISTERED: AtomicBool = AtomicBool::new(false);

// global mouse click epoch for cancellation and event dispatch
pub static MOUSE_CLICK_EPOCH: Mutex<u64> = Mutex::new(0);

// global toolbar native menu open state
pub static TOOLBAR_MENU_OPEN: AtomicBool = AtomicBool::new(false);

// whether mouse wheel scrolling hides the toolbar
pub static TOOLBAR_HIDE_ON_SCROLL: AtomicBool = AtomicBool::new(true);

// global registered shortcuts mapping
pub static REGISTERED_SHORTCUTS: LazyLock<Mutex<HashMap<u32, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// distinguish TextGO's simulated input from physical keys and other applications' input
pub const SIMULATED_INPUT_MARKER: u32 = 0x0054_474f;

// global ClipboardContext instance for clipboard access
pub static CLIPBOARD: LazyLock<Mutex<Result<ClipboardContext, String>>> =
    LazyLock::new(|| Mutex::new(ClipboardContext::new().map_err(|e| e.to_string())));

// global force get selection state (clipboard fallback)
pub static FORCE_GET_SELECTION: AtomicBool = AtomicBool::new(true);

// global copy on select state (mouse-triggered selections are kept in the clipboard)
pub static COPY_ON_SELECT: AtomicBool = AtomicBool::new(false);

fn is_triple_click_tracked() -> bool {
    TRIPLE_CLICK_REGISTERED.load(Ordering::Relaxed) || COPY_ON_SELECT.load(Ordering::Relaxed)
}

// delay before loading screenshot OCR models in the background after launch
const OCR_WARM_UP_DELAY_SECS: u64 = 5;

// global copy key setting (true = Ctrl+C, false = Ctrl+Insert)
pub static USE_CTRL_C: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
use tauri_nspanel::{
    tauri_panel, CollectionBehavior, ManagerExt, PanelLevel, StyleMask, TrackingAreaOptions,
    WebviewWindowExt,
};

// define toolbar panel for macOS
#[cfg(target_os = "macos")]
tauri_panel! {
    panel!(ToolbarPanel {
        config: {
            // can't be the main window
            can_become_main_window: false,
            // can receive keyboard input
            can_become_key_window: true,
            // only becomes key when needed
            becomes_key_only_if_needed: true,
            // floats above other windows
            is_floating_panel: true,
            // works with modal dialogs
            works_when_modal: true,
            // doesn't hide when app deactivates
            hides_on_deactivate: false
        }
        with: {
            // enable mouse tracking for the panel
            tracking_area: {
                options: TrackingAreaOptions::new()
                    .active_always()
                    .mouse_entered_and_exited()
                    .mouse_moved()
                    .cursor_update(),
                auto_resize: true
            }
        }
    })

    panel_event!(ToolbarPanelEventHandler {})
}

/// Take a panel off the screen at once when it is hidden.
///
/// AppKit fades panels out by default, which would keep the selection overlay over a finished pin
/// for about 0.15 seconds.
#[cfg(target_os = "macos")]
fn hide_without_fading(panel: &objc2_app_kit::NSWindow) {
    panel.setAnimationBehavior(objc2_app_kit::NSWindowAnimationBehavior::None);
}

// define screenshot OCR selection panel for macOS
// (a separate module because each tauri_panel! invocation imports the same helpers)
#[cfg(target_os = "macos")]
#[allow(clippy::unused_unit)] // panel_event! requires explicit unit return types
mod capture_panel {
    use crate::commands::abort_open_selection;
    use tauri::{AppHandle, Manager, WebviewWindow};
    use tauri_nspanel::{CollectionBehavior, PanelLevel, StyleMask, WebviewWindowExt};

    tauri_nspanel::tauri_panel! {
        panel!(CapturePanel {
            config: {
                // can't be the main window
                can_become_main_window: false,
                // receives Escape while selecting a region
                can_become_key_window: true,
                // covers fullscreen windows and the menu bar
                is_floating_panel: true,
                // doesn't hide when app deactivates
                hides_on_deactivate: false
            }
        })

        panel_event!(CapturePanelEventHandler {
            window_did_resign_key(notification: &NSNotification) -> ()
        })
    }

    /// Convert the capture window to a non-activating panel so the source app keeps focus.
    pub fn setup(window: &WebviewWindow, app: &AppHandle) {
        let Ok(panel) = window.to_panel::<CapturePanel>() else {
            return;
        };
        let handler = CapturePanelEventHandler::new();

        // cancel the selection when another window takes keyboard focus
        let app_handle = app.clone();
        handler.window_did_resign_key(move |_notification| {
            abort_open_selection(&app_handle);
        });

        // above the menu bar, Dock and other floating panels
        panel.set_level(PanelLevel::ScreenSaver.value());
        panel.set_style_mask(StyleMask::empty().nonactivating_panel().into());
        panel.set_collection_behavior(
            CollectionBehavior::new()
                .full_screen_auxiliary()
                .can_join_all_spaces()
                .into(),
        );
        panel.set_event_handler(Some(handler.as_ref()));
        crate::hide_without_fading(panel.as_panel());
    }
}

// define screenshot OCR pin panel for macOS
#[cfg(target_os = "macos")]
mod pin_panel {
    use tauri::{Manager, WebviewWindow};
    use tauri_nspanel::{CollectionBehavior, PanelLevel, StyleMask, WebviewWindowExt};

    tauri_nspanel::tauri_panel! {
        panel!(PinPanel {
            config: {
                // can't be the main window
                can_become_main_window: false,
                // receives Escape and copy shortcuts
                can_become_key_window: true,
                // floats above normal windows, below the toolbar
                is_floating_panel: true,
                // doesn't hide when app deactivates
                hides_on_deactivate: false
            }
        })
    }

    /// Convert the pin window to a non-activating panel so the source app stays active.
    pub fn setup(window: &WebviewWindow) {
        let Ok(panel) = window.to_panel::<PinPanel>() else {
            return;
        };
        // below the toolbar panel (level 5)
        panel.set_level(PanelLevel::Floating.value());
        panel.set_style_mask(StyleMask::empty().nonactivating_panel().into());
        panel.set_collection_behavior(CollectionBehavior::new().full_screen_auxiliary().into());
        crate::hide_without_fading(panel.as_panel());
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // register single instance plugin
    #[allow(unused_mut)]
    let mut builder =
        tauri::Builder::default().plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_focus();
            }
        }));

    // register nspanel plugin on macOS
    #[cfg(target_os = "macos")]
    {
        builder = builder.plugin(tauri_nspanel::init());
    }

    builder
        // lets a main window whose first load stalled reload when it is shown
        .on_page_load(track_page_load)
        .plugin(tauri_plugin_os::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_http::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_autostart::Builder::new().build())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(handle_keyboard_event)
                .build(),
        )
        .plugin(
            tauri_plugin_log::Builder::new()
                .clear_targets()
                .target(Target::new(TargetKind::Stdout))
                .with_colors(ColoredLevelConfig::default())
                .filter(|metadata| {
                    let is_enigo =
                        metadata.target() == "enigo" || metadata.target().starts_with("enigo::");
                    !is_enigo || metadata.level() <= log::Level::Info
                })
                .level(
                    // load log level from RUST_LOG env variable
                    std::env::var("RUST_LOG")
                        .ok()
                        .and_then(|level| level.parse().ok())
                        .unwrap_or(if cfg!(dev) {
                            LevelFilter::Info
                        } else {
                            LevelFilter::Off
                        }),
                )
                .build(),
        )
        .setup(setup_app)
        .invoke_handler(tauri::generate_handler![
            show_main_window,
            hide_main_window,
            toggle_main_window,
            mark_popup_initialized,
            mark_toolbar_initialized,
            get_toolbar_zoom_factor,
            set_toolbar_menu_open,
            set_toolbar_position,
            set_toolbar_position_offset,
            show_popup,
            show_popup_sameplace,
            focus_popup_source,
            position_toolbar,
            show_toolbar,
            show_toolbar_regardless,
            navigate_to,
            register_shortcut,
            unregister_shortcut,
            is_shortcut_registered,
            pause_shortcut_handling,
            resume_shortcut_handling,
            set_long_press_enabled,
            set_long_press_duration,
            set_triple_click_registered,
            set_ibeam_cursor_enabled,
            set_toolbar_hide_on_scroll,
            set_force_get_selection,
            set_copy_on_select,
            set_copy_key,
            get_selection,
            get_clipboard_text,
            set_clipboard_text,
            set_clipboard_image,
            clear_clipboard,
            execute_python,
            execute_javascript,
            execute_shell,
            execute_powershell,
            detect_natural_language,
            try_install_delta,
            enter_text,
            send_key,
            send_cut_keys,
            send_copy_keys,
            send_paste_keys,
            set_tray_locale,
            show_about,
            check_accessibility,
            open_accessibility,
            check_screen_recording,
            open_screen_recording,
            get_app_id,
            is_blocked,
            cancel_capture,
            finish_capture,
            get_captured_image,
            pin_image_ready,
            close_pin,
            move_pin,
            get_pin_position,
            get_pinned_capture,
            get_ocr_languages,
            preload_ocr_engine,
            recognize_captured_image
        ])
        .build(tauri::generate_context!())
        .expect("error while running tauri application")
        .run(handle_run_event);
}

/// Application setup function.
fn setup_app(app: &mut App) -> Result<(), Box<dyn std::error::Error>> {
    let app_handle = app.app_handle().clone();
    #[cfg(target_os = "windows")]
    platform::init_clipboard_window(&app_handle)?;

    // store app handle globally
    if let Ok(mut handle) = APP_HANDLE.lock() {
        *handle = Some(app_handle.clone());
    }

    input::start_mouse_listener();

    // load the screenshot OCR models after startup settles, so the first capture is quick
    let warm_up_handle = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(OCR_WARM_UP_DELAY_SECS)).await;
        warm_up_ocr_after_startup(&warm_up_handle);
    });

    // setup system tray
    initialize_tray(&app_handle)?;

    // setup main window
    setup_window(
        app,
        "main",
        Some(|_window: &WebviewWindow, app: &AppHandle| {
            // hide main window if minimizeToTray is enabled
            if let Ok(store) = app.store(SETTINGS_STORE) {
                let minimize_to_tray = store.get("minimizeToTray").and_then(|v| v.as_bool());
                if !minimize_to_tray.unwrap_or(false) {
                    show_window(app, "main");
                }
            }
        }),
    );

    // setup toolbar window
    setup_window(
        app,
        "toolbar",
        #[allow(unused_variables)]
        Some(|window: &WebviewWindow, app: &AppHandle| {
            // convert to panel on macOS
            #[cfg(target_os = "macos")]
            {
                if let Ok(panel) = window.to_panel::<ToolbarPanel>() {
                    let handler = ToolbarPanelEventHandler::new();

                    // setup mouse hover activation
                    let app_handle = app.clone();
                    let window_label = window.label().to_string();
                    handler.on_mouse_entered(move |_event| {
                        if let Ok(panel) = app_handle.get_webview_panel(&window_label) {
                            panel.make_key_window();
                            let _ = app_handle.emit("toolbar-entered", ());
                        }
                    });

                    let app_handle = app.clone();
                    let window_label = window.label().to_string();
                    handler.on_mouse_exited(move |_event| {
                        if let Ok(panel) = app_handle.get_webview_panel(&window_label) {
                            panel.resign_key_window();
                            let _ = app_handle.emit("toolbar-exited", ());
                        }
                    });

                    // set the window to custom level 5
                    // above normal floating windows (level 4)
                    panel.set_level(PanelLevel::Custom(5).value());

                    // prevent app activation when clicked
                    panel.set_style_mask(StyleMask::empty().nonactivating_panel().into());

                    // allow display over fullscreen windows and on all spaces
                    panel.set_collection_behavior(
                        CollectionBehavior::new()
                            .full_screen_auxiliary()
                            .can_join_all_spaces()
                            .into(),
                    );

                    // attach the event handler
                    panel.set_event_handler(Some(handler.as_ref()));

                    hide_without_fading(panel.as_panel());
                }
            }

            // prevent position deviation on first show
            let _ = window.set_size(tauri::Size::Logical(tauri::LogicalSize {
                width: 1.0,
                height: 1.0,
            }));
        }),
    );

    // setup popup window
    setup_window(
        app,
        "popup",
        Some(|window: &WebviewWindow, app: &AppHandle| {
            let app_handle = app.clone();

            #[cfg(target_os = "windows")]
            let popup_window = window.clone();

            // hide popup window when it loses focus if not pinned
            window.on_window_event(move |event| {
                if let WindowEvent::Focused(false) = event {
                    if let Ok(store) = app_handle.store(SETTINGS_STORE) {
                        let popup_pinned = store.get("popupPinned").and_then(|v| v.as_bool());
                        if !popup_pinned.unwrap_or(false) {
                            // check focus state again after 100ms delay on Windows
                            // https://github.com/tauri-apps/tauri/issues/10767
                            #[cfg(target_os = "windows")]
                            {
                                std::thread::sleep(std::time::Duration::from_millis(100));
                                if popup_window.is_focused().unwrap_or(false) {
                                    return;
                                }
                            }

                            hide_window(&app_handle, "popup");
                        }
                    }
                }
            });
        }),
    );

    // setup screenshot OCR selection window
    setup_window(
        app,
        CAPTURE_WINDOW,
        Some(|window: &WebviewWindow, app: &AppHandle| {
            #[cfg(target_os = "macos")]
            capture_panel::setup(window, app);

            // cancel the selection when the overlay loses focus or is closed
            let app_handle = app.clone();
            window.on_window_event(move |event| match event {
                #[cfg(not(target_os = "macos"))]
                WindowEvent::Focused(false) => abort_open_selection(&app_handle),
                WindowEvent::CloseRequested { .. } => abort_open_selection(&app_handle),
                _ => {}
            });
        }),
    );

    // setup screenshot OCR pin window
    setup_window(
        app,
        PIN_WINDOW,
        Some(|window: &WebviewWindow, app: &AppHandle| {
            #[cfg(target_os = "macos")]
            pin_panel::setup(window);

            // release the capture when the window is closed by the system, e.g. Alt+F4
            let app_handle = app.clone();
            window.on_window_event(move |event| {
                if let WindowEvent::CloseRequested { .. } = event {
                    dismiss_pin(&app_handle);
                }
            });
        }),
    );

    // listen for deep link URLs
    app.deep_link().on_open_url(move |event| {
        if let Some(url) = event.urls().first() {
            // strip scheme from URL (textgo://settings/script -> /settings/script)
            let url = url.as_str();
            let url = url.strip_prefix("textgo:/").unwrap_or(url);
            navigate_to(app_handle.clone(), url.to_string());
        }
    });

    Ok(())
}

/// Setup window to hide on close instead of quitting, with optional configuration.
fn setup_window<F>(app: &App, label: &str, configure: Option<F>) -> Option<()>
where
    F: FnOnce(&WebviewWindow, &AppHandle) + 'static,
{
    let window = app.get_webview_window(label)?;
    let app_handle = window.app_handle().clone();

    // execute optional configuration closure
    if let Some(configure) = configure {
        configure(&window, &app_handle);
    }

    // setup hide on close behavior
    let label = label.to_string();
    window.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            hide_window(&app_handle, &label);
            // emit window hide event
            let hide_event = format!("hide-{}", label);
            let _ = app_handle.emit(&hide_event, ());
        }
    });

    Some(())
}

/// Runtime event handler function.
#[allow(unused_variables)]
fn handle_run_event(app: &AppHandle, event: RunEvent) {
    // handle Reopen event on macOS
    #[cfg(target_os = "macos")]
    if let RunEvent::Reopen {
        has_visible_windows: false,
        ..
    } = event
    {
        // show main window when no visible windows
        show_window(app, "main");
        // also show dock icon
        let _ = app.set_dock_visibility(true);
    }
}
