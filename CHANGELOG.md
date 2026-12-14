# Wakefold changelog

This log covers the Rust runtime and its derive macros. Desktop and daemon
changes belong in the [Paperwing changelog](apps/paperwing/CHANGELOG.md).

## Unreleased

- Added `WorkspaceStore::chat_transcript` to page through visible root
  messages and their context without loading activity or child runs.

- Added `WorkspaceStore::queue_prepared_chat_turn` to prepare inputs before
  dispatch. A turn with extra context records a `turn_context` event. Use
  a runtime that understands this event to replay those conversations.

- Added `wakefold::VERSION` so hosts can report the linked runtime version.
- Added `WorkspaceStore::saved_chat_details` to read stored titles, first
  visible prompts and active wait kinds for a page of chats in one query.
  Existing saved chat methods retain their title and wait selection behavior.

## Release process

1. Set the Wakefold version in `[workspace.package]` in the root `Cargo.toml`.
   Both `wakefold` and `wakefold-macros` inherit it. Update the
   `wakefold-macros` dependency version in `crates/core/Cargo.toml` to match.
2. Run `cargo update --workspace` and review the lockfile. A Wakefold-only
   bump changes the versions of those two packages. Run the
   [workspace checks](apps/paperwing/README.md#verification).
3. Move the relevant entries under a dated version heading and keep an
   Unreleased section for future changes. Tag the release commit
   `wakefold-vX.Y.Z`. Paperwing releases have their own tags.
