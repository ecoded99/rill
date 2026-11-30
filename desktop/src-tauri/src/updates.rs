use reqwest::{Client, StatusCode, Url, header::HeaderValue};
use serde::Deserialize;
use std::time::Duration;
use tauri::{AppHandle, State};
use tauri_plugin_updater::{Update, UpdaterExt};

const GITHUB: &str = "https://api.github.com/repos/ecoded99/rill";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    state: String,
}

impl Release {
    fn asset(&self, name: &str) -> Result<Url, String> {
        let asset = self
            .assets
            .iter()
            .find(|asset| asset.name == name && asset.state == "uploaded" && asset.id > 0)
            .ok_or_else(|| format!("The release is missing {name}."))?;
        Url::parse(&format!("{GITHUB}/releases/assets/{}", asset.id))
            .map_err(|error| error.to_string())
    }
}

async fn find_update(
    app: &AppHandle,
    client: &Client,
    token: &str,
) -> Result<Option<Update>, String> {
    let token = token.trim();
    if token.len() > 512 || token.bytes().any(|byte| !byte.is_ascii_graphic()) {
        return Err("Enter a valid GitHub token.".into());
    }
    let mut request = client
        .get(format!("{GITHUB}/releases/latest"))
        .header("User-Agent", "Rill-Windows")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("Accept", "application/vnd.github+json");
    let authorization = if token.is_empty() {
        None
    } else {
        let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "Enter a valid GitHub token.")?;
        value.set_sensitive(true);
        request = request.header("Authorization", value.clone());
        Some(value)
    };
    let response = request
        .send()
        .await
        .map_err(|_| "Rill could not reach GitHub.")?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
            return Err(
                "GitHub denied access. Check that your token can read Contents in ecoded99/rill."
                    .into(),
            );
        }
        status => return Err(format!("GitHub returned HTTP {status}.")),
    }
    let release: Release = response
        .json()
        .await
        .map_err(|_| "GitHub returned invalid release information.")?;
    let manifest = release.asset("latest.json")?;
    let installer = release.asset("Rill-Windows-x64-Setup.exe")?;
    let mut builder = app
        .updater_builder()
        .endpoints(vec![manifest])
        .map_err(|_| "Invalid GitHub update endpoint.")?
        .header("Accept", "application/octet-stream")
        .map_err(|_| "Invalid GitHub update headers.")?
        .header("X-GitHub-Api-Version", "2022-11-28")
        .map_err(|_| "Invalid GitHub update headers.")?
        .timeout(Duration::from_secs(180))
        // Reqwest strips Authorization when GitHub redirects to its asset CDN.
        .configure_client(|request| request.https_only(true));
    if let Some(value) = authorization {
        builder = builder
            .header("Authorization", value)
            .map_err(|_| "Invalid GitHub token.")?;
    }
    let update = builder
        .build()
        .map_err(|_| "Rill could not open the updater.")?
        .check()
        .await
        .map_err(|_| "Rill could not read the Windows update from GitHub.")?;
    if let Some(update) = &update {
        if update.download_url != installer
            || release.tag_name.strip_prefix('v') != Some(update.version.as_str())
        {
            return Err("The update manifest does not match the GitHub release.".into());
        }
    }
    Ok(update)
}

#[tauri::command]
pub async fn check_app_update(
    app: AppHandle,
    client: State<'_, Client>,
    token: String,
) -> Result<Option<String>, String> {
    Ok(find_update(&app, &client, &token)
        .await?
        .map(|update| update.version))
}

#[tauri::command]
pub async fn install_app_update(
    app: AppHandle,
    client: State<'_, Client>,
    token: String,
    version: String,
) -> Result<(), String> {
    let update = find_update(&app, &client, &token)
        .await?
        .filter(|update| update.version == version)
        .ok_or("The available release changed. Check for updates again.")?;
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(|_| "Rill could not download, verify, or start the Windows installer.".into())
}
