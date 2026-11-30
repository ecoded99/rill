use tauri::AppHandle;
use tauri_plugin_updater::{Update, UpdaterExt};

const RELEASES: &str = "https://github.com/ecoded99/rill/releases";

async fn find_update(app: &AppHandle) -> Result<Option<Update>, String> {
    let update = app
        .updater_builder()
        .timeout(std::time::Duration::from_secs(180))
        .configure_client(|client| client.https_only(true))
        .build()
        .map_err(|_| "Rill could not open the updater.")?
        .check()
        .await
        .map_err(|_| "Rill could not check GitHub Releases for a Windows update.")?;
    if let Some(update) = &update {
        let expected = format!(
            "{RELEASES}/download/v{}/Rill-Windows-x64-Setup.exe",
            update.version
        );
        if update.download_url.as_str() != expected {
            return Err("The Windows installer URL does not match the GitHub release.".into());
        }
    }
    Ok(update)
}

#[tauri::command]
pub async fn check_app_update(app: AppHandle) -> Result<Option<String>, String> {
    Ok(find_update(&app).await?.map(|update| update.version))
}

#[tauri::command]
pub async fn install_app_update(app: AppHandle, version: String) -> Result<(), String> {
    let update = find_update(&app)
        .await?
        .filter(|update| update.version == version)
        .ok_or("The available release changed. Check for updates again.")?;
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(|_| "Rill could not download, verify, or start the Windows installer.".into())
}
