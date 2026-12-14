# Paperwing changelog

This log covers the app, daemon and shared chat types. The
[Wakefold changelog](../../CHANGELOG.md) covers the runtime.

## Unreleased

- [Search chats](README.md#search-chats) on the selected server by
  message, reply, attachment name or artifact name. Follow a highlighted
  result to its turn or open a specific artifact revision.

- Attach multiple files of any format to a message, inspect the destination
  and transfer progress, and resume interrupted uploads. The agent gets
  workspace file metadata with each turn. See [attachment limits and
  compatibility](README.md#attach-files-to-a-message).

- Moved the app to `apps/paperwing`. The executable names, saved data
  locations and `cargo desktop` command stay the same.
- The desktop executable reports the Paperwing version. The daemon
  reports both the Paperwing and linked Wakefold versions. The macOS app
  bundle takes its version from the UI package.
- The daemon now chooses the fallback title and pending action shown in
  saved chats. Existing API responses and saved data remain compatible.

## Release process

1. Set the same explicit package version in `ui/Cargo.toml`,
   `daemon/Cargo.toml` and `chat-ui/Cargo.toml`. Leave the Wakefold
   workspace version and the development launcher version unchanged.
2. From the repository root, run `cargo update --workspace` and check that
   only those three package versions changed. Run the
   [workspace checks](README.md#verification) and confirm the CLI versions
   and the macOS bundle version.
3. Move the changes into a dated version section, keep an Unreleased
   section and tag the release commit `paperwing-vX.Y.Z`. Record the linked
   Wakefold version in the release notes for troubleshooting.
