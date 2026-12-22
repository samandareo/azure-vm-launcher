# azure-au-launcher

A lightweight **Tauri v2 + Rust** desktop utility (system tray, compact control window, and headless CLI flags) that automates an on-demand **Azure VM → Tailscale exit node → incognito browser** workflow on Linux.

It talks directly to the **Azure Compute REST API** (`reqwest`) with a scoped Service Principal—no local `az` CLI or `curl` subprocess required.

## Features

- **Direct Azure REST API control:** Reads power state (`instanceView`), starts the VM, and calls `deallocate` (stopping compute billing rather than just powering off).
- **In-memory OAuth2 token caching:** Reuses the Azure bearer token until 60 seconds before expiry, refreshing automatically if credentials change.
- **Route-aware IP verification & rollback:** Disables idle HTTP connection pooling (`pool_max_idle_per_host(0)`) so outbound IP checks follow Tailscale route switches right away; clears the exit node if the public IP fails to change.
- **Safe disconnect sequence:** Clears the Tailscale exit node before calling Azure `deallocate` so local connectivity stays intact.
- **Three ways to run:** Compact GUI window, system tray menu (`Connect Session`, `Disconnect & Deallocate`, `Open Window`, `Quit`), or headless CLI flags (`--connect`, `--disconnect`, `--toggle`) for window-manager keybinds.
- **Local-only credentials:** Reads config from `$XDG_CONFIG_HOME/azure-au-vpn/config.json` (fallback: `~/.config/azure-au-vpn/config.json`) with `0600` file permissions on Unix.

## How It Works

**Connect**
1. Records your current public IP via `https://api.ipify.org` and checks VM power state via Azure `instanceView`.
2. Sends `POST .../start` if the VM is not already `VM running`.
3. Polls `tailscale status --json` until the configured peer reports `Online: true` and `ExitNodeOption: true`.
4. Runs `tailscale set --exit-node=<peer-ip>` (with `--exit-node-allow-lan-access` controlled by config).
5. Confirms the public IP changed (rolls back the exit node if unchanged or unreachable) and spawns the configured incognito browser window.

**Disconnect**
1. Runs `tailscale set --exit-node=` and pauses briefly so the next request leaves over your normal connection.
2. Sends `POST .../deallocate` to release Azure compute resources.

## Prerequisites

- **Rust** stable toolchain (via [rustup](https://rustup.rs/) — Rust 1.92+ recommended for current `reqwest` and `tray-icon` crates)
- **Node.js & npm** (for Vite / Tauri CLI)
- **Tailscale** installed locally, with your Azure VM already advertising an exit node (and approved in the Tailscale admin console)
- **System libraries (Arch Linux / Omarchy):**
  ```bash
  sudo pacman -S --needed webkit2gtk-4.1 base-devel curl file openssl libayatana-appindicator
  ```
  *(On other distros, install the matching Tauri v2 WebKitGTK 4.1 and AppIndicator dev packages.)*
- **Passwordless Tailscale switching (one-time):**
  ```bash
  sudo tailscale set --operator=$USER
  ```
- **Tip:** Disable key expiry for the VM node in the Tailscale admin console (**Machines → `...` → Disable Key Expiry**) so an intermittently booted exit node stays authorized.

## Azure Setup (One-Time in Azure Cloud Shell)

Run this in **Azure Cloud Shell (Bash)** to create a least-privilege custom role and a Service Principal scoped strictly to a single VM (`read`, `instanceView/read`, `start/action`, `deallocate/action`):

```bash
RG="your-resource-group"
VM="your-vm-name"
ROLE_NAME="VM Start Stop Deallocate ($VM)"

SUB_ID=$(az account show --query id -o tsv)
RG_ID="/subscriptions/$SUB_ID/resourceGroups/$RG"
VM_ID=$(az vm show -g "$RG" -n "$VM" --query id -o tsv)

az role definition create --role-definition "{
  \"Name\": \"$ROLE_NAME\",
  \"Description\": \"Read status, start, and deallocate $VM\",
  \"Actions\": [
    \"Microsoft.Compute/virtualMachines/read\",
    \"Microsoft.Compute/virtualMachines/instanceView/read\",
    \"Microsoft.Compute/virtualMachines/start/action\",
    \"Microsoft.Compute/virtualMachines/deallocate/action\"
  ],
  \"NotActions\": [],
  \"AssignableScopes\": [\"$RG_ID\"]
}"

# Note: --skip-assignment prints a deprecation warning in newer Azure CLI versions
# but prevents assigning the default broad Contributor role.
SP_JSON=$(az ad sp create-for-rbac \
  --name "$VM-launcher" \
  --skip-assignment \
  --years 1)

APP_ID=$(echo "$SP_JSON" | jq -r .appId)
CLIENT_SECRET=$(echo "$SP_JSON" | jq -r .password)
TENANT_ID=$(echo "$SP_JSON" | jq -r .tenant)

# Wait briefly and re-run if Azure RBAC is still propagating the new role definition.
az role assignment create \
  --assignee "$APP_ID" \
  --role "$ROLE_NAME" \
  --scope "$VM_ID"
```

Keep Azure's built-in **Auto-shutdown** enabled on the VM (**Operations → Auto-shutdown**) as a backstop in case you close your laptop without disconnecting.

## Configuration

Create `~/.config/azure-au-vpn/config.json` with restricted permissions (`600`):

```bash
mkdir -p ~/.config/azure-au-vpn
chmod 700 ~/.config/azure-au-vpn
cat <<'EOF' > ~/.config/azure-au-vpn/config.json
{
  "resource_group": "your-resource-group",
  "vm_name": "your-vm-name",
  "tailscale_peer": "your-tailscale-hostname-or-ip",
  "allow_lan_access": true,
  "browser_bin": "chromium",
  "browser_args": ["--incognito", "--new-window", "--ozone-platform=wayland"],
  "startup_url": "[https://example.com](https://example.com)",
  "poll_timeout_secs": 120,
  "api_version": "2026-04-01",
  "azure": {
    "subscription_id": "00000000-0000-0000-0000-000000000000",
    "tenant_id": "00000000-0000-0000-0000-000000000000",
    "client_id": "00000000-0000-0000-0000-000000000000",
    "client_secret": "YOUR_CLIENT_SECRET"
  }
}
EOF
chmod 600 ~/.config/azure-au-vpn/config.json
```

| Field | Description |
| :--- | :--- |
| `resource_group` / `vm_name` | Target Azure resource group and VM name. |
| `tailscale_peer` | Matches Tailscale `HostName`, `DNSName` prefix, or `TailscaleIPs` entry. |
| `allow_lan_access` | Passes `--exit-node-allow-lan-access=true/false` to `tailscale set`. |
| `browser_bin` / `browser_args` | Browser binary and flags launched after the exit node IP check passes. |
| `startup_url` | Optional URL opened in the incognito window (leave `""` for a blank tab). |
| `poll_timeout_secs` | Seconds to wait for the VM's Tailscale peer to come online before timing out. |
| `api_version` | Azure Compute REST API version (default: `2026-04-01`). |
| `azure.*` | Service Principal credentials for `https://management.azure.com/.default`. |

Rotate the Entra ID `client_secret` before expiry (every ~6 months is a good cadence).

## Development & Build

```bash
npm install

# Run Rust unit tests and TypeScript check
cargo test --manifest-path src-tauri/Cargo.toml && npx tsc --noEmit

# Start in development mode (GUI + tray)
npm run tauri dev

# Build standalone release binary
npm run tauri build -- --no-bundle
```

The release binary is written to `src-tauri/target/release/azure-au-launcher`.

> **NVIDIA / Wayland note:** If WebKitGTK opens a blank window on an NVIDIA GPU, launch with:
> ```bash
> WEBKIT_DISABLE_DMABUF_RENDERER=1 npm run tauri dev
> ```

## CLI Usage & Hyprland Binding

Run headless without opening the window:

```bash
./src-tauri/target/release/azure-au-launcher --connect
./src-tauri/target/release/azure-au-launcher --disconnect
./src-tauri/target/release/azure-au-launcher --toggle
```

Example Hyprland binding (`~/.config/hypr/bindings.conf`):

```ini
bind = SUPER SHIFT, M, exec, /path/to/azure-au-launcher/src-tauri/target/release/azure-au-launcher --toggle
```

## Project Structure

```text
azure-au-launcher/
├── src/
│   └── App.tsx                       # Control panel UI & progress event listener
├── src-tauri/
│   ├── Cargo.toml                    # Tauri v2, tokio, serde, reqwest (native-tls)
│   ├── tauri.conf.json               # Window config & bundle identifier
│   ├── capabilities/default.json     # Tauri v2 window permissions
│   └── src/
│       ├── main.rs                   # Entry point
│       └── lib.rs                    # Azure REST client, Tailscale runner, tray, CLI & tests
└── package.json
```

## Security Notes

- Do not commit `config.json` or hardcode Entra ID secrets in source files; keep secrets in `~/.config/azure-au-vpn/config.json` (`chmod 600`) outside the repository.
- Grant only the four VM actions above scoped to the single VM resource rather than subscription-wide `Contributor` or `Virtual Machine Contributor`.
- If you fork or publish this repo, check defaults in `src-tauri/src/lib.rs` and `src-tauri/tauri.conf.json` before pushing.

## License

MIT (add a `LICENSE` file if you plan to accept reuse or contributions).
