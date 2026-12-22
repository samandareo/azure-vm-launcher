use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    process::Stdio,
    sync::{Once, OnceLock},
    time::{Duration, Instant},
};
use tauri::{
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager,
};
use tokio::{process::Command, sync::Mutex};

fn default_api_version() -> String {
    "2026-04-01".into()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AzureConfig {
    pub subscription_id: String,
    pub tenant_id: String,
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub resource_group: String,
    pub vm_name: String,
    pub tailscale_peer: String,
    pub allow_lan_access: bool,
    pub browser_bin: String,
    pub browser_args: Vec<String>,
    pub startup_url: String,
    pub poll_timeout_secs: u64,
    #[serde(default = "default_api_version")]
    pub api_version: String,
    #[serde(default)]
    pub azure: AzureConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            resource_group: String::new(),
            vm_name: String::new(),
            tailscale_peer: String::new(),
            allow_lan_access: true,
            browser_bin: "chromium".into(),
            browser_args: vec![
                "--incognito".into(),
                "--new-window".into(),
                "--ozone-platform=wayland".into(),
            ],
            startup_url: String::new(),
            poll_timeout_secs: 120,
            api_version: default_api_version(),
            azure: AzureConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    pub vm_state: String,
    pub tailscale_online: bool,
    pub exit_node_active: bool,
    pub public_ip: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProgressEvent {
    pub step: String,
    pub message: String,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default = "default_expires_in")]
    expires_in: u64,
}

fn default_expires_in() -> u64 {
    3599
}

#[derive(Debug, Deserialize)]
struct InstanceViewResponse {
    #[serde(default)]
    statuses: Vec<InstanceViewStatus>,
}

#[derive(Debug, Deserialize)]
struct InstanceViewStatus {
    #[serde(default)]
    code: String,
    #[serde(rename = "displayStatus", default)]
    display_status: String,
}

#[derive(Debug, Deserialize)]
struct TsStatus {
    #[serde(rename = "Peer", default)]
    peer: HashMap<String, TsPeer>,
}

#[derive(Debug, Deserialize)]
struct TsPeer {
    #[serde(rename = "HostName", default)]
    host_name: String,
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Vec<String>,
    #[serde(rename = "Online", default)]
    online: bool,
    #[serde(rename = "ExitNode", default)]
    exit_node: bool,
    #[serde(rename = "ExitNodeOption", default)]
    exit_node_option: bool,
}

struct CachedToken {
    access_token: String,
    expires_at: Instant,
    tenant_id: String,
    client_id: String,
    client_secret: String,
}

static HTTP: OnceLock<Client> = OnceLock::new();
static TOKEN_CACHE: OnceLock<Mutex<Option<CachedToken>>> = OnceLock::new();
static ENV_INIT: Once = Once::new();

fn http() -> &'static Client {
    HTTP.get_or_init(|| {
        Client::builder()
            .timeout(Duration::from_secs(15))
            // Disable idle pooling so every request follows Tailscale route switches immediately.
            .pool_max_idle_per_host(0)
            .build()
            .expect("failed to build reqwest client")
    })
}

fn token_cache() -> &'static Mutex<Option<CachedToken>> {
    TOKEN_CACHE.get_or_init(|| Mutex::new(None))
}

fn config_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("azure-au-vpn")
}

fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

fn init_env() {
    ENV_INIT.call_once(|| {
        let _ = dotenvy::dotenv();
        let user_env = config_dir().join(".env");
        if user_env.exists() {
            let _ = dotenvy::from_path(&user_env);
        }
    });
}

fn parse_bool_env(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn apply_env_with<F>(cfg: &mut AppConfig, mut get: F)
where
    F: FnMut(&str) -> Option<String>,
{
    let mut non_empty = |key: &str| -> Option<String> {
        get(key)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };

    if let Some(v) = non_empty("AZURE_SUBSCRIPTION_ID") {
        cfg.azure.subscription_id = v;
    }
    if let Some(v) = non_empty("AZURE_TENANT_ID") {
        cfg.azure.tenant_id = v;
    }
    if let Some(v) = non_empty("AZURE_CLIENT_ID") {
        cfg.azure.client_id = v;
    }
    if let Some(v) = non_empty("AZURE_CLIENT_SECRET") {
        cfg.azure.client_secret = v;
    }
    if let Some(v) = non_empty("AZURE_RESOURCE_GROUP") {
        cfg.resource_group = v;
    }
    if let Some(v) = non_empty("AZURE_VM_NAME") {
        cfg.vm_name = v;
    }
    if let Some(v) = non_empty("AZURE_API_VERSION") {
        cfg.api_version = v;
    }
    if let Some(v) = non_empty("TAILSCALE_PEER") {
        cfg.tailscale_peer = v;
    }
    if let Some(v) = non_empty("ALLOW_LAN_ACCESS").and_then(|s| parse_bool_env(&s)) {
        cfg.allow_lan_access = v;
    }
    if let Some(v) = non_empty("BROWSER_BIN") {
        cfg.browser_bin = v;
    }
    if let Some(v) = non_empty("BROWSER_ARGS") {
        cfg.browser_args = v.split_whitespace().map(str::to_string).collect();
    }
    if let Some(v) = non_empty("STARTUP_URL") {
        cfg.startup_url = v;
    }
    if let Some(v) = non_empty("POLL_TIMEOUT_SECS").and_then(|s| s.parse::<u64>().ok()) {
        cfg.poll_timeout_secs = v;
    }
}

fn apply_env_overrides(cfg: &mut AppConfig) {
    apply_env_with(cfg, |k| std::env::var(k).ok());
}

#[tauri::command]
fn load_config() -> Result<AppConfig, String> {
    init_env();
    let path = config_path();
    let mut cfg = if !path.exists() {
        let default_cfg = AppConfig::default();
        let _ = save_config(default_cfg.clone());
        default_cfg
    } else {
        let raw = fs::read_to_string(&path).map_err(|e| format!("Read config failed: {e}"))?;
        serde_json::from_str(&raw).map_err(|e| format!("Parse config failed: {e}"))?
    };
    apply_env_overrides(&mut cfg);
    Ok(cfg)
}

#[tauri::command]
fn save_config(cfg: AppConfig) -> Result<(), String> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Create config dir failed: {e}"))?;
    }
    let json = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("Open config failed: {e}"))?;
        file.write_all(json.as_bytes())
            .map_err(|e| format!("Write config failed: {e}"))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("Chmod config failed: {e}"))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&path, json).map_err(|e| format!("Write config failed: {e}"))?;
    }
    Ok(())
}

fn validate_azure_config(az: &AzureConfig) -> Result<(), String> {
    let fields = [
        ("subscription_id", "AZURE_SUBSCRIPTION_ID", &az.subscription_id),
        ("tenant_id", "AZURE_TENANT_ID", &az.tenant_id),
        ("client_id", "AZURE_CLIENT_ID", &az.client_id),
        ("client_secret", "AZURE_CLIENT_SECRET", &az.client_secret),
    ];
    for (name, env_key, val) in fields {
        let trimmed = val.trim();
        if trimmed.is_empty() || trimmed.contains("PASTE_") {
            return Err(format!(
                "Missing azure.{name}. Set {env_key} in .env or fill in {}",
                config_path().display()
            ));
        }
    }
    Ok(())
}

fn validate_vm_config(cfg: &AppConfig) -> Result<(), String> {
    if cfg.resource_group.trim().is_empty() {
        return Err(format!(
            "Missing resource_group. Set AZURE_RESOURCE_GROUP in .env or fill in {}",
            config_path().display()
        ));
    }
    if cfg.vm_name.trim().is_empty() {
        return Err(format!(
            "Missing vm_name. Set AZURE_VM_NAME in .env or fill in {}",
            config_path().display()
        ));
    }
    Ok(())
}

fn vm_base_url(cfg: &AppConfig) -> String {
    format!(
        "https://management.azure.com/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Compute/virtualMachines/{}",
        cfg.azure.subscription_id.trim(),
        cfg.resource_group.trim(),
        cfg.vm_name.trim(),
    )
}

async fn get_azure_token(cfg: &AzureConfig) -> Result<String, String> {
    validate_azure_config(cfg)?;

    let mut guard = token_cache().lock().await;
    if let Some(cached) = guard.as_ref() {
        let same_creds = cached.tenant_id == cfg.tenant_id
            && cached.client_id == cfg.client_id
            && cached.client_secret == cfg.client_secret;
        if same_creds && Instant::now() < cached.expires_at {
            return Ok(cached.access_token.clone());
        }
    }

    let url = format!(
        "https://login.microsoftonline.com/{}/oauth2/v2.0/token",
        cfg.tenant_id.trim()
    );
    let resp = http()
        .post(&url)
        .form(&[
            ("client_id", cfg.client_id.trim()),
            ("client_secret", cfg.client_secret.trim()),
            ("grant_type", "client_credentials"),
            ("scope", "https://management.azure.com/.default"),
        ])
        .send()
        .await
        .map_err(|e| format!("Azure token request failed: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Azure token HTTP {status}: {body}"));
    }

    let parsed: TokenResponse = resp
        .json()
        .await
        .map_err(|e| format!("Bad Azure token JSON: {e}"))?;
    let ttl = parsed.expires_in.saturating_sub(60);
    let token = parsed.access_token.clone();

    *guard = Some(CachedToken {
        access_token: parsed.access_token,
        expires_at: Instant::now() + Duration::from_secs(ttl),
        tenant_id: cfg.tenant_id.clone(),
        client_id: cfg.client_id.clone(),
        client_secret: cfg.client_secret.clone(),
    });

    Ok(token)
}

fn parse_instance_view_power_state(json_str: &str) -> Result<String, String> {
    let view: InstanceViewResponse =
        serde_json::from_str(json_str).map_err(|e| format!("Bad instanceView JSON: {e}"))?;
    for s in view.statuses {
        if let Some(short) = s.code.strip_prefix("PowerState/") {
            if !s.display_status.is_empty() {
                return Ok(s.display_status);
            }
            return Ok(format!("VM {short}"));
        }
    }
    Ok("unknown".into())
}

async fn azure_get_power_state(cfg: &AppConfig) -> Result<String, String> {
    validate_vm_config(cfg)?;
    let token = get_azure_token(&cfg.azure).await?;
    let url = format!(
        "{}/instanceView?api-version={}",
        vm_base_url(cfg),
        cfg.api_version.trim()
    );
    let resp = http()
        .get(&url)
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| format!("Azure instanceView request failed: {e}"))?;

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("Azure instanceView HTTP {status}: {body}"));
    }
    parse_instance_view_power_state(&body)
}

async fn azure_vm_action(cfg: &AppConfig, action: &str) -> Result<(), String> {
    validate_vm_config(cfg)?;
    let token = get_azure_token(&cfg.azure).await?;
    let url = format!(
        "{}/{action}?api-version={}",
        vm_base_url(cfg),
        cfg.api_version.trim()
    );
    let resp = http()
        .post(&url)
        .bearer_auth(&token)
        .body("")
        .send()
        .await
        .map_err(|e| format!("Azure {action} request failed: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Azure {action} HTTP {status}: {body}"));
    }
    Ok(())
}

async fn run_cmd(bin: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(bin)
        .args(args)
        .output()
        .await
        .map_err(|e| format!("Failed to spawn `{bin}`: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(format!("`{bin} {}` failed: {}{}", args.join(" "), err, stdout));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn find_ts_peer(json_str: &str, target: &str) -> Result<Option<(bool, bool, String)>, String> {
    let ts: TsStatus =
        serde_json::from_str(json_str).map_err(|e| format!("Bad tailscale JSON: {e}"))?;
    let needle = target.to_lowercase();
    for p in ts.peer.values() {
        let host_match = p.host_name.to_lowercase() == needle;
        let dns_match = p
            .dns_name
            .trim_end_matches('.')
            .to_lowercase()
            .starts_with(&format!("{needle}."));
        let ip_match = p.tailscale_ips.iter().any(|ip| ip == target);
        if host_match || dns_match || ip_match {
            let exit_target = p
                .tailscale_ips
                .first()
                .cloned()
                .unwrap_or_else(|| p.host_name.clone());
            return Ok(Some((p.online && p.exit_node_option, p.exit_node, exit_target)));
        }
    }
    Ok(None)
}

async fn get_public_ip() -> String {
    let res = http()
        .get("https://api.ipify.org")
        .timeout(Duration::from_secs(8))
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() => r
            .text()
            .await
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "unknown".into()),
        _ => "unknown".into(),
    }
}

fn emit_progress(app: Option<&AppHandle>, step: &str, message: &str) {
    println!("[{step}] {message}");
    if let Some(handle) = app {
        let _ = handle.emit(
            "session-progress",
            ProgressEvent {
                step: step.into(),
                message: message.into(),
            },
        );
    }
}

pub async fn status_inner(cfg: &AppConfig) -> Result<StatusReport, String> {
    let vm_state = azure_get_power_state(cfg).await?;
    let ts_json = run_cmd("tailscale", &["status", "--json"]).await?;
    let (tailscale_online, exit_node_active) = match find_ts_peer(&ts_json, &cfg.tailscale_peer)? {
        Some((online, active, _)) => (online, active),
        None => (false, false),
    };
    let public_ip = get_public_ip().await;
    Ok(StatusReport {
        vm_state,
        tailscale_online,
        exit_node_active,
        public_ip,
    })
}

pub async fn connect_inner(app: Option<&AppHandle>, cfg: &AppConfig) -> Result<StatusReport, String> {
    validate_azure_config(&cfg.azure)?;
    validate_vm_config(cfg)?;
    if cfg.tailscale_peer.trim().is_empty() {
        return Err(format!(
            "Missing tailscale_peer. Set TAILSCALE_PEER in .env or fill in {}",
            config_path().display()
        ));
    }
    emit_progress(app, "check", "Checking current IP and Azure VM state...");
    let ip_before = get_public_ip().await;
    let vm_state = azure_get_power_state(cfg).await?;

    if vm_state != "VM running" {
        emit_progress(app, "azure", &format!("Starting {} (was {vm_state})...", cfg.vm_name));
        azure_vm_action(cfg, "start").await?;
    }

    emit_progress(app, "tailscale", "Waiting for VM & Tailscale exit node to come online...");
    let deadline = Instant::now() + Duration::from_secs(cfg.poll_timeout_secs);
    let exit_target: String;
    loop {
        if Instant::now() > deadline {
            return Err(format!(
                "Timed out after {}s waiting for Tailscale peer `{}`",
                cfg.poll_timeout_secs, cfg.tailscale_peer
            ));
        }
        if let Ok(ts_json) = run_cmd("tailscale", &["status", "--json"]).await {
            if let Ok(Some((ready, _, target))) = find_ts_peer(&ts_json, &cfg.tailscale_peer) {
                if ready {
                    exit_target = target;
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }

    emit_progress(app, "exit-node", &format!("Enabling Tailscale exit node ({exit_target})..."));
    let lan_flag = if cfg.allow_lan_access {
        "--exit-node-allow-lan-access=true"
    } else {
        "--exit-node-allow-lan-access=false"
    };
    let exit_flag = format!("--exit-node={exit_target}");
    run_cmd("tailscale", &["set", &exit_flag, lan_flag]).await?;

    tokio::time::sleep(Duration::from_secs(2)).await;
    let ip_after = get_public_ip().await;
    if ip_after == "unknown" || ip_after == ip_before {
        let _ = run_cmd("tailscale", &["set", "--exit-node="]).await;
        return Err(format!(
            "Exit node set, but outbound IP did not change (before: {ip_before}, after: {ip_after}). Rolled back exit node."
        ));
    }

    emit_progress(app, "browser", &format!("IP changed to {ip_after}. Launching incognito browser..."));
    let mut cmd = Command::new(&cfg.browser_bin);
    cmd.args(&cfg.browser_args);
    if !cfg.startup_url.trim().is_empty() {
        cmd.arg(cfg.startup_url.trim());
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to launch `{}`: {e}", cfg.browser_bin))?;

    emit_progress(app, "done", &format!("Connected via {ip_after}"));
    Ok(StatusReport {
        vm_state: "VM running".into(),
        tailscale_online: true,
        exit_node_active: true,
        public_ip: ip_after,
    })
}

pub async fn disconnect_inner(app: Option<&AppHandle>, cfg: &AppConfig) -> Result<StatusReport, String> {
    emit_progress(app, "exit-node", "Clearing Tailscale exit node first...");
    let _ = run_cmd("tailscale", &["set", "--exit-node="]).await;
    tokio::time::sleep(Duration::from_secs(1)).await;

    emit_progress(app, "azure", &format!("Deallocating {}...", cfg.vm_name));
    azure_vm_action(cfg, "deallocate").await?;

    let public_ip = get_public_ip().await;
    emit_progress(app, "done", "Exit node cleared & VM deallocation started.");
    Ok(StatusReport {
        vm_state: "VM deallocating".into(),
        tailscale_online: false,
        exit_node_active: false,
        public_ip,
    })
}

#[tauri::command]
async fn get_status() -> Result<StatusReport, String> {
    let cfg = load_config()?;
    status_inner(&cfg).await
}

#[tauri::command]
async fn connect_session(app: AppHandle) -> Result<StatusReport, String> {
    let cfg = load_config()?;
    connect_inner(Some(&app), &cfg).await
}

#[tauri::command]
async fn disconnect_session(app: AppHandle) -> Result<StatusReport, String> {
    let cfg = load_config()?;
    disconnect_inner(Some(&app), &cfg).await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--connect" || a == "--disconnect" || a == "--toggle") {
        let cfg = load_config().expect("Failed to load config");
        let res = tauri::async_runtime::block_on(async {
            if args.iter().any(|a| a == "--connect") {
                connect_inner(None, &cfg).await
            } else if args.iter().any(|a| a == "--disconnect") {
                disconnect_inner(None, &cfg).await
            } else {
                let st = status_inner(&cfg).await?;
                if st.exit_node_active || st.vm_state == "VM running" {
                    disconnect_inner(None, &cfg).await
                } else {
                    connect_inner(None, &cfg).await
                }
            }
        });
        if let Err(e) = res {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
        return;
    }

    tauri::Builder::default()
        .setup(|app| {
            let connect_i = MenuItem::with_id(app, "connect", "Connect Session", true, None::<&str>)?;
            let disconnect_i = MenuItem::with_id(app, "disconnect", "Disconnect & Deallocate", true, None::<&str>)?;
            let show_i = MenuItem::with_id(app, "show", "Open Window", true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&connect_i, &disconnect_i, &show_i, &quit_i])?;

            let mut tray = TrayIconBuilder::new()
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "connect" => {
                        let handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Ok(cfg) = load_config() {
                                let _ = connect_inner(Some(&handle), &cfg).await;
                            }
                        });
                    }
                    "disconnect" => {
                        let handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Ok(cfg) = load_config() {
                                let _ = disconnect_inner(Some(&handle), &cfg).await;
                            }
                        });
                    }
                    "show" => {
                        if let Some(win) = app.get_webview_window("main") {
                            let _ = win.show();
                            let _ = win.set_focus();
                        }
                    }
                    "quit" => app.exit(0),
                    _ => {}
                });

            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_config,
            save_config,
            get_status,
            connect_session,
            disconnect_session
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_instance_view_power_state() {
        let sample = r#"{
            "statuses": [
                {"code": "ProvisioningState/succeeded", "displayStatus": "Provisioning succeeded"},
                {"code": "PowerState/deallocated", "displayStatus": "VM deallocated"}
            ]
        }"#;
        assert_eq!(parse_instance_view_power_state(sample).unwrap(), "VM deallocated");
    }

    #[test]
    fn falls_back_when_display_status_missing() {
        let sample = r#"{"statuses": [{"code": "PowerState/running"}]}"#;
        assert_eq!(parse_instance_view_power_state(sample).unwrap(), "VM running");
    }

    #[test]
    fn rejects_empty_azure_config() {
        assert!(validate_azure_config(&AzureConfig::default()).is_err());
    }

    #[test]
    fn rejects_empty_vm_config() {
        assert!(validate_vm_config(&AppConfig::default()).is_err());
    }

    #[test]
    fn builds_vm_base_url() {
        let mut cfg = AppConfig::default();
        cfg.azure.subscription_id = "sub-123".into();
        cfg.resource_group = "example-rg".into();
        cfg.vm_name = "example-vm".into();
        assert_eq!(
            vm_base_url(&cfg),
            "https://management.azure.com/subscriptions/sub-123/resourceGroups/example-rg/providers/Microsoft.Compute/virtualMachines/example-vm"
        );
    }

    #[test]
    fn finds_tailscale_peer() {
        let sample = r#"{
            "Peer": {
                "node1": {
                    "HostName": "example-vm",
                    "DNSName": "example-vm.tailnet.ts.net.",
                    "TailscaleIPs": ["100.64.0.1"],
                    "Online": true,
                    "ExitNode": false,
                    "ExitNodeOption": true
                }
            }
        }"#;
        let found = find_ts_peer(sample, "example-vm").unwrap().unwrap();
        assert_eq!(found, (true, false, "100.64.0.1".into()));
    }

    #[test]
    fn applies_env_overrides_and_ignores_blank_values() {
        let mut cfg = AppConfig::default();
        cfg.resource_group = "existing-rg".into();

        let vars: HashMap<&str, &str> = [
            ("AZURE_SUBSCRIPTION_ID", "sub-abc"),
            ("AZURE_TENANT_ID", "tenant-abc"),
            ("AZURE_CLIENT_ID", "client-abc"),
            ("AZURE_CLIENT_SECRET", "secret-abc"),
            ("AZURE_RESOURCE_GROUP", "   "),
            ("AZURE_VM_NAME", "my-vpn-vm"),
            ("TAILSCALE_PEER", "my-vpn-vm"),
            ("ALLOW_LAN_ACCESS", "false"),
            ("BROWSER_BIN", "brave"),
            ("BROWSER_ARGS", "--incognito --new-window"),
            ("STARTUP_URL", "https://example.com"),
            ("POLL_TIMEOUT_SECS", "90"),
        ]
        .into_iter()
        .collect();

        apply_env_with(&mut cfg, |k| vars.get(k).map(|v| (*v).to_string()));

        assert_eq!(cfg.azure.subscription_id, "sub-abc");
        assert_eq!(cfg.azure.tenant_id, "tenant-abc");
        assert_eq!(cfg.azure.client_id, "client-abc");
        assert_eq!(cfg.azure.client_secret, "secret-abc");
        assert_eq!(cfg.resource_group, "existing-rg");
        assert_eq!(cfg.vm_name, "my-vpn-vm");
        assert_eq!(cfg.tailscale_peer, "my-vpn-vm");
        assert!(!cfg.allow_lan_access);
        assert_eq!(cfg.browser_bin, "brave");
        assert_eq!(cfg.browser_args, vec!["--incognito", "--new-window"]);
        assert_eq!(cfg.startup_url, "https://example.com");
        assert_eq!(cfg.poll_timeout_secs, 90);
    }
}
