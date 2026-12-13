# Pro Tool (Rust)

Find available Discord usernames. A from-scratch rewrite of [Pro Tool](https://github.com/hoqf/pro-tool) in Rust:
a small, fast Windows app with the same look and the same data files.

> **Work in progress.** The Python version is the one to use until this one does everything it does.

## Status

| Stage | What | Done |
|---|---|---|
| 1 | Window, local server, page, settings, encrypted accounts (read) | ✅ |
| 2 | Accounts: add, test, replace, import, cycle, profile pictures (auto-switch comes with scanning) | ✅ |
| 3 | Scanning: names, real words, word builder, ratings, pacing, auto-switch, results, history, presets, test mode | ✅ |
| 4 | Webhooks: cards, send, rename, name and picture, found-name messages, summary, live scoreboard | ✅ |
| 5 | Tray icon, Windows notifications, minimize to background, rounded window, test mode | ✅ |
| 6 | Signed self-updates (own signing key, hidden build number) | ✅ |
| 7 | Setup: install, repair, uninstall (ProToolSetup, own folder and shortcuts) | ✅ |
| 8 | Release script (build, personal-info check, sign, publish) | ✅ |

## Build

Needs [Rust](https://rustup.rs) and Windows 10 or 11 (the window uses Edge WebView2, built into Windows).

```
cargo build --release
```

The app is `target/release/ProTool.exe`. Settings, accounts and results are kept in a `dist` folder next to it,
in the same format as the Python version. Tokens are encrypted with your Windows account.

Run `ProTool.exe --headless` to start only the local server (http://127.0.0.1:8767/) without a window.

## Release

```
python release.py "What changed"            # build, sign and publish the next update
python release.py "What changed" --dry-run  # everything except uploading
```

It builds the app and `ProToolSetup.exe` (Setup with the app inside), stops if either contains the
publisher's user name or home folder, signs the Setup and publishes it with `update.json` as a GitHub
release. Setup is the only download; copies of the app update by taking the app out of the signed Setup. Copies of
the app offer it the next time they open. Needs Python with `cryptography`, the GitHub CLI and the
publisher's signing key (kept outside this folder).

## Credit and license

Based on DSV by suenerve (github.com/suenerve/DSV). Non-commercial use only - see [LICENSE](LICENSE).

Automating a Discord user account is against Discord's Terms of Service and can get the account limited
or banned. Use it at your own risk.
