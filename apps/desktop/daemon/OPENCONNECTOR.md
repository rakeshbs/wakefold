# Native OpenConnector companion

Paperwing starts the installed OpenConnector companion by default on macOS, Linux, and Windows. Download a pinned standalone binary for your OS and CPU, check it against `SHA256SUMS` from the same release, and install it beside `daemon.json` under `openconnector/open-connector` (`openconnector/open-connector.exe` on Windows). Set the executable bit on macOS and Linux. Paperwing starts the installed binary from disk on each daemon restart. [OpenConnector release binaries](https://github.com/oomol-lab/open-connector/blob/main/docs/single-binary.md#download)

## Open the console

After starting the daemon, open the console at `http://localhost:3000`. Paperwing generates an admin token and encryption key on the first launch and saves them in `state_directory/openconnector/credentials.json`. Use the `admin_token` value to sign in to the console. Keep the credentials file with your data when backing up or moving the installation. Existing installations using `OOMOL_CONNECT_ADMIN_TOKEN` and `OOMOL_CONNECT_ENCRYPTION_KEY` in the daemon launch environment can keep using those values.

Set `"openconnector": null` in `daemon.json` to disable the companion. To use a different loopback port, set `"openconnector": {"port": 3001}`. Keep the port stable for OAuth callbacks. To require a companion at a specific executable path, use an explicit configuration.

```json
{
  "openconnector": {
    "executable": "./openconnector/open-connector",
    "port": 3000
  }
}
```

The daemon waits for `/health` before loading MCP tools. If an automatically detected companion fails to start, Paperwing logs the error and continues starting the daemon. OpenConnector stops on daemon shutdown or unexpected exit. Windows uses process termination for shutdown, matching the upstream binary's behavior. [Upstream shutdown notes](https://github.com/oomol-lab/open-connector/blob/main/docs/single-binary.md#notes)

## Connect accounts in Paperwing

Open **Connections** on the local Paperwing profile. **Connect Google** shows Gmail, Drive, Docs, and Sheets. Use **Open Google Cloud** to create a Google Web application OAuth client for your local OpenConnector callback. Enter its client ID and paste its secret, then select **Save and open browser** to give consent. Paperwing reuses that configuration for Google services that still need setup. On later connections, select **Sign in with Google**. [Google OAuth setup](https://oomol.com/en/docs/openconnector-google-oauth-app/)

For each account or service, open **Agent access**, select the exact actions the agent can use, and save. For example, select `gmail.send_email` to let the agent email an artifact by its published ID and revision. Agent action grants and disconnects take effect while the daemon is running. OpenConnector keeps the provider credentials locally.

Use **MCP servers** for manual bindings, including remote profiles and separately managed MCP servers.

## Manual OpenConnector bindings

1. Configure a Google OAuth client and authorize the accounts in OpenConnector’s console. Register `http://localhost:3000/oauth/callback` with Google, using the configured port if it differs. [Google OAuth setup](https://oomol.com/en/docs/openconnector-google-oauth-app/)
2. Create a runtime token in the console’s **Access** tab. Scope it to the intended account connections and actions, put its value in `PAPERWING_OPENCONNECTOR_TOKEN` in the daemon launch environment, and restart the daemon. [Runtime token permissions](https://github.com/oomol-lab/open-connector/blob/main/docs/runtime-api.md#access-surfaces)
3. Set `"allow_mcp_configuration": true` in `daemon.json` to edit MCP servers through the app. In **MCP servers**, add a **Streamable HTTP** server at `http://127.0.0.1:3000/mcp` with `PAPERWING_OPENCONNECTOR_TOKEN` as the bearer token environment variable. Discover tools and grant them to a skill. Saved bindings take effect on daemon restart.
