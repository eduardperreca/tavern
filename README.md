# Tavern

A native Matrix chat client written in Rust, with a Discord-style layout.
No webview, no Electron.

Built on [matrix-rust-sdk](https://github.com/matrix-org/matrix-rust-sdk) and [iced](https://iced.rs).

## Status

Early MVP. Works today:

- Password login, session restored on restart, logout
- Spaces as a Discord-style server bar (subspaces folded in), Home for rooms outside any space
- Room history with "Load older" scrollback, live via sync
- Sending plain-text messages (end-to-end encrypted rooms included)
- Unlocking older encrypted history with your recovery key; keys are fetched from backup on demand

Not yet: media, replies, reactions, emoji device verification.

## Run

```sh
cargo run --release
```

The access token and a random store passphrase live in the OS keychain (Keychain, Credential Manager, Secret Service). `~/.tavern` holds only the encrypted store.

`TAVERN_DIR=/some/dir cargo run` runs a separate profile, e.g. a second account.

## Test

```sh
cargo test                                   # unit tests
scripts/dev-server.sh && cargo test -- --ignored   # end-to-end against a throwaway Synapse in Docker
```

## License

MIT
