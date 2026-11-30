#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod updates;

use rill_host::boot::{Management, manage as manage_service};
use rill_host::{Host, HostConfig, HostStatus};
use rill_protocol::{Call, Role, Route};
use std::sync::Arc;
use tauri::{
    Manager, State,
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
};
use tokio::sync::Mutex;

#[derive(Default)]
struct Running(Mutex<Option<Arc<Host>>>);

#[tauri::command]
async fn exchange_host(
    client: State<'_, reqwest::Client>,
    host: String,
    route: Route,
    envelope: Call,
) -> Result<serde_json::Value, String> {
    if rill_protocol::unb64(&host).map_or(true, |bytes| bytes.len() != 32) {
        return Err("Invalid host identity.".into());
    }
    let origin = route.validate().map_err(|error| error.to_string())?;
    let url = origin
        .join(&format!("v1/host/{host}"))
        .map_err(|error| error.to_string())?;
    let response = client
        .post(url)
        .json(&envelope)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status();
    let body = response.bytes().await.map_err(|error| error.to_string())?;
    if body.len() > rill_protocol::MAX_CALL {
        return Err("Host response is too large.".into());
    }
    let value: serde_json::Value =
        serde_json::from_slice(&body).map_err(|error| error.to_string())?;
    if status.is_success() {
        Ok(value)
    } else {
        Err(value["error"]
            .as_str()
            .unwrap_or("The host could not be reached.")
            .into())
    }
}

#[tauri::command]
async fn default_config() -> HostConfig {
    HostConfig {
        tailnet: rill_host::find_tailscale().await,
        ..HostConfig::default()
    }
}

#[tauri::command]
async fn start_host(
    app: tauri::AppHandle,
    state: State<'_, Running>,
    config: HostConfig,
) -> Result<HostStatus, String> {
    let mut running = state.0.lock().await;
    if let Some(host) = running.as_ref() {
        return Ok(host.status());
    }
    if let Some(value) = service_call(Management::Configure {
        config: config.clone(),
    })
    .await?
    {
        return serde_json::from_value(value).map_err(|error| error.to_string());
    }
    let path = app
        .path()
        .app_local_data_dir()
        .map_err(|error| error.to_string())?;
    let host = Host::start(&path, config)
        .await
        .map_err(|error| format!("{error:#}"))?;
    let status = host.status();
    *running = Some(host);
    Ok(status)
}

#[tauri::command]
async fn stop_host(state: State<'_, Running>) -> Result<(), String> {
    if let Some(host) = state.0.lock().await.take() {
        host.stop();
    } else {
        service_call(Management::Stop).await?;
    }
    Ok(())
}

#[tauri::command]
async fn host_status(state: State<'_, Running>) -> Result<Option<HostStatus>, String> {
    if let Some(host) = state.0.lock().await.as_ref() {
        return Ok(Some(host.status()));
    }
    match service_call(Management::Status).await? {
        Some(value) => serde_json::from_value(value).map_err(|error| error.to_string()),
        None => Ok(None),
    }
}

#[tauri::command]
async fn invite_device(state: State<'_, Running>, role: Role) -> Result<String, String> {
    let running = state.0.lock().await;
    if let Some(host) = running.as_ref() {
        return host.invite(role).map_err(|error| error.to_string());
    }
    let result = service_call(Management::Invite { role })
        .await?
        .ok_or("Start sharing this PC first.")?;
    serde_json::from_value(result).map_err(|error| error.to_string())
}

#[tauri::command]
async fn select_display(state: State<'_, Running>, id: String) -> Result<(), String> {
    let running = state.0.lock().await;
    if let Some(host) = running.as_ref() {
        return host.select(&id).map_err(|error| error.to_string());
    }
    service_call(Management::Select { id })
        .await?
        .ok_or("Start sharing this PC first.")?;
    Ok(())
}

#[tauri::command]
async fn revoke_device(state: State<'_, Running>, id: String) -> Result<(), String> {
    let running = state.0.lock().await;
    if let Some(host) = running.as_ref() {
        return host.revoke(&id).map_err(|error| error.to_string());
    }
    service_call(Management::Revoke { id })
        .await?
        .ok_or("Start sharing this PC first.")?;
    Ok(())
}

async fn service_call(command: Management) -> Result<Option<serde_json::Value>, String> {
    manage_service(command)
        .await
        .map_err(|error| format!("{error:#}"))
}

fn main() {
    let _ = tracing_subscriber::fmt().with_env_filter("warn").try_init();
    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(Running::default())
        .manage(
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(13))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("create the signaling client"),
        )
        .setup(|app| {
            let open = MenuItem::with_id(app, "open", "Open Rill", true, None::<&str>)?;
            let stop = MenuItem::with_id(app, "stop", "Stop sharing", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit Rill", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &stop, &quit])?;
            let mut tray = TrayIconBuilder::new().menu(&menu).tooltip("Rill");
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.on_menu_event(|app, event| match event.id().as_ref() {
                "open" => {
                    if let Some(window) = app.get_webview_window("main") {
                        let _ = window.show();
                        let _ = window.set_focus();
                    }
                }
                "stop" => {
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = stop_host(app.state::<Running>()).await;
                    });
                }
                "quit" => app.exit(0),
                _ => {}
            })
            .build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            default_config,
            start_host,
            stop_host,
            host_status,
            invite_device,
            select_display,
            revoke_device,
            exchange_host,
            updates::check_app_update,
            updates::install_app_update
        ])
        .run(tauri::generate_context!())
        .expect("start Rill");
}
