# Tavern

A native Matrix chat client written in Rust, with a Discord-style layout.
No webview, no Electron.

Built on [matrix-rust-sdk](https://github.com/matrix-org/matrix-rust-sdk) and [iced](https://iced.rs).

## Status

Early MVP. Works today:

- Password login, session restored on restart
- Spaces as a Discord-style server bar (subspaces folded in), Home for rooms outside any space
- Last 50 messages of the open room, live via sync
- Sending plain-text messages (end-to-end encrypted rooms included)

Not yet: scrollback, media, replies, reactions, device verification.
Without verification or key backup, a fresh login cannot read encrypted history sent before it.

## Run

```sh
cargo run --release
```

The access token and a random store passphrase live in the OS keychain (Keychain, Credential Manager, Secret Service). `~/.tavern` holds only the encrypted store.

## License

MIT
