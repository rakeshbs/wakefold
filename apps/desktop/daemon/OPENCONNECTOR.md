# Native OpenConnector companion

Paperwing can supervise one native OpenConnector process per daemon state directory on macOS, Linux, and Windows. Download a pinned standalone binary for your OS and CPU, and check it against `SHA256SUMS` from the same release. [OpenConnector release binaries](https://github.com/oomol-lab/open-connector/blob/main/docs/single-binary.md#download)

## Enable the companion

Add these fields to the daemon JSON:

```json
{
  "allow_mcp_configuration": true,
  "openconnector": {
    "executable": "./open-connector-darwin-arm64",
    "port": 3000
  }
}
```

Use the filename for the host platform, such as `open-connector-linux-x64` or `open-connector-windows-x64.exe`. An absolute path works too. The `port` defaults to `3000`. Use a free loopback port and keep it stable for OAuth callbacks.

Set `OOMOL_CONNECT_ADMIN_TOKEN` and `OOMOL_CONNECT_ENCRYPTION_KEY` to strong random values in the daemon launch environment. Start the daemon and open the console at `http://localhost:3000`. Credentials persist under `state_directory/openconnector`. Keep the same encryption key when restarting or backing up that directory.

The daemon waits for `/health` before loading MCP tools. OpenConnector stops on daemon shutdown. The supervisor also stops it when the daemon exits unexpectedly. Windows uses process termination for shutdown, matching the upstream binary's behavior. [Upstream shutdown notes](https://github.com/oomol-lab/open-connector/blob/main/docs/single-binary.md#notes)

## Connect accounts and grant access

1. Configure a Google OAuth client and authorize the accounts in OpenConnector’s console. Register `http://localhost:3000/oauth/callback` with Google, using the configured port if it differs. [Google OAuth setup](https://oomol.com/en/docs/openconnector-google-oauth-app/)
2. Create a runtime token in the console’s **Access** tab. Scope it to the intended account connections and actions, put its value in `PAPERWING_OPENCONNECTOR_TOKEN` in the daemon launch environment, and restart the daemon. [Runtime token permissions](https://github.com/oomol-lab/open-connector/blob/main/docs/runtime-api.md#access-surfaces)
3. In **MCP servers**, add a **Streamable HTTP** server at `http://127.0.0.1:3000/mcp` with `PAPERWING_OPENCONNECTOR_TOKEN` as the bearer token environment variable. Discover tools and grant them to a skill. Saved bindings take effect on daemon restart.
