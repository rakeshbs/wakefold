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

Open **Connections** on the local Paperwing profile. Search the full list by service name or saved account name. Each service appears once, with an action for connecting or managing its accounts.

**Connect** uses an existing local OAuth client, a public preset, or registers a public client directly with the provider. Automatic registration supports ClickUp MCP, ClosedLoop, Granola, Linear MCP, Longbridge, Notion MCP, OpenAlex MCP, PostHog, Search1API, and Sunsama MCP. Longbridge’s automatic connection requests read-only account and trade scopes. Your browser opens for consent, and OpenConnector saves the connection locally.

Choose **Manage** on a service to see its saved accounts, check their status, edit agent access, reconnect, or add another account. For a service that works without sign-in, **Choose tools** opens its permissions.

**Add API key** and **Add credentials** show the provider’s required and optional input fields. Expand **Setup instructions** for help. Saved keys and secrets stay in OpenConnector’s encrypted local storage. Use **Edit credentials** to replace them on the same account. OpenConnector validates the replacement before saving it.

Search for Gmail, Google Drive, Google Docs, or Google Sheets in **Connections**. A service with a ready OAuth client shows **Connect**. Select the service name to see account settings or use a different sign-in method.

If a service shows **Set up sign-in**, the person setting up this device can choose **Set up on this device**. Under **Callback URL (redirect URI)**, choose **Copy URL**. Paste it into the provider’s **Callback URL** or **Redirect URI** field so the provider can send you back to Paperwing after sign-in. Paperwing shows the address for the port this installation uses.

For Google, **Open Google Cloud** takes you to **Clients**. Choose **Create client**, select **Web application**, then choose **Add URI** under **Authorized redirect URIs** and paste the copied address. After creating the client, enter its ID and secret in Paperwing and select **Save and open browser**. Each person signs in with their own Google account. Paperwing can reuse the saved client for Gmail, Drive, Docs, and Sheets on this device. **Open setup guide** includes the steps for enabling APIs and configuring consent in a new Google project. [Google OAuth setup for OpenConnector](https://oomol.com/en/docs/openconnector-google-oauth-app/)

For each account or service, open **Agent access** and choose the actions the agent can use. **Select all** and **Deselect all** apply to every action for that account, including actions hidden by search. Choose **Save access** to apply the selection. For example, select `gmail.send_email` to let the agent email an artifact by its published ID and revision. Agent action grants and disconnects take effect while the daemon is running. OpenConnector keeps the provider credentials locally.

For a Google Docs preview, enable **Get Document By Id** along with the editing actions. On macOS the Workspace preview refreshes after successful agent edits. You can reopen the document from **Artifacts** or choose **Open in Google Docs** to edit in your browser.

Use **MCP servers** for manual bindings, including remote profiles and separately managed MCP servers.

## Public OAuth presets

For a provider that accepts pre-registered public desktop clients, a Paperwing build can include a JSON manifest through the build-time `PAPERWING_PUBLIC_OAUTH_PRESETS` variable. An administrator can also place `openconnector-oauth-presets.json` beside `daemon.json`. Paperwing reads these settings when the daemon starts and preserves existing OAuth clients in OpenConnector. A provider must advertise PKCE S256 and public token exchange in the installed release to use a preset. Client secrets and private fields belong in local OpenConnector setup.

```json
{
  "version": 1,
  "providers": {
    "your-provider-id": {
      "clientId": "your-public-desktop-client-id",
      "requestedScopes": ["your-provider-scope"]
    }
  }
}
```

## Manual OpenConnector bindings

1. Configure a Google OAuth client and authorize the accounts in OpenConnector’s console. Register `http://localhost:3000/oauth/callback` with Google, using the configured port if it differs. [Google OAuth setup](https://oomol.com/en/docs/openconnector-google-oauth-app/)
2. Create a runtime token in the console’s **Access** tab. Scope it to the intended account connections and actions, put its value in `PAPERWING_OPENCONNECTOR_TOKEN` in the daemon launch environment, and restart the daemon. [Runtime token permissions](https://github.com/oomol-lab/open-connector/blob/main/docs/runtime-api.md#access-surfaces)
3. Set `"allow_mcp_configuration": true` in `daemon.json` to edit MCP servers through the app. In **MCP servers**, add a **Streamable HTTP** server at `http://127.0.0.1:3000/mcp` with `PAPERWING_OPENCONNECTOR_TOKEN` as the bearer token environment variable. Discover tools and grant them to a skill. Saved bindings take effect on daemon restart.
