<p align="center">
  <img src="assets/rustbook-banner.png" alt="RustBook — a cross-device notepad" width="100%">
</p>

# RustBook

A shared notepad for quick project notes, synced across iPhone, Mac, and Windows.

It is deliberately small: a list of notes on the left, a plain-text title and body on the right,
autosave, copy, and a private link you can open on your other devices. No accounts, no tags, no dashboards.

The note editor also has a light formatting toolbar (the pill at the bottom): an **Aa** menu for
titles, headings, lists, quotes and monospaced text, a checklist, tables, and a selection bubble for
bold, italic and underline. Markdown-style shortcuts work while typing (`# `, `- `, `1. `, `> `,
`[ ] `, ```` ``` ````), inline formatting like bold, italics, underline and strikethrough syncs
across devices and survives refreshes, and every formatted note still stores plain title and body
text so it stays readable everywhere.

Everything is written in Rust: the server, the shared sync rules, the browser app (compiled to
WebAssembly), and the sharing script.

## Download a release

Prebuilt files are attached to each
[GitHub Release](https://github.com/VroomNASCAR/RustBook/releases/latest):

| Platform | Single-file desktop app | Archive |
| --- | --- | --- |
| Windows (x64) | `RustBook.exe` | `rustbook-windows-x64.zip` |
| macOS (Apple silicon) | `rustbook-macos-arm64` | `rustbook-macos-arm64.tar.gz` |
| macOS (Intel) | `rustbook-macos-x64` | `rustbook-macos-x64.tar.gz` |
| Linux (x64) | `rustbook-linux-x64` | `rustbook-linux-x64.tar.gz` |

**Just want to run it?** Download the single-file app for your platform (on Windows that is
`RustBook.exe`), put it anywhere you like — such as your Desktop — and run it. It has the server, the
RustBook app and assets built in, so you do not need Rust, `cargo`, or a terminal. It starts RustBook
in its own desktop window (not a browser tab), uses the RustBook logo as the app icon, and uses
[ngrok](https://ngrok.com/download) for the public share link when ngrok is installed:

```bash
ngrok config add-authtoken <your-ngrok-token>
```

On macOS / Linux, mark the downloaded file executable once:
`chmod +x rustbook-macos-arm64` (and on macOS, if Gatekeeper blocks it:
`xattr -dr com.apple.quarantine rustbook-macos-arm64`). On Windows, SmartScreen may ask you to confirm
running an app downloaded from the internet.

The archives contain `rustbook-share`, `rustbook-server` and the windowed desktop app (`RustBook.exe`
on Windows, `RustBook` elsewhere) together with `public/` and `assets/`. Run `rustbook-share` (or
`RustBook`) from the extracted folder:

- **Windows (PowerShell):** `.\rustbook-share.exe` (or `.\RustBook.exe`)
- **macOS / Linux:** `./rustbook-share` (or `./RustBook`)

### Where your notebooks are saved

RustBook keeps notebooks in one stable per-user folder, no matter where the executable lives or which
folder you run `cargo run` from:

| Platform | Notes folder |
| --- | --- |
| Windows | `%APPDATA%\RustBook\data` |
| macOS | `~/Library/Application Support/RustBook/data` |
| Linux | `$XDG_DATA_HOME/rustbook/data` (usually `~/.local/share/rustbook/data`) |

Set `RUSTBOOK_DATA_DIR` (or pass `--data-dir <folder>` to `RustBook`) to choose another folder.

If you already have an older `data/` folder in a RustBook checkout or extracted release, RustBook
automatically copies those notebooks into the notes folder on startup — **your existing saved notebook
is kept**, and the old files are left untouched as a backup. Because `cargo run` and the single-file
desktop app both use this same folder, starting RustBook either way opens the same notebook.

## Update RustBook

Every time `rustbook-share` starts, it checks GitHub for a newer version and, if one is available,
asks in the terminal:

```
RustBook v2.1.0 is available (you have v2.0.0). Update now? [Y/N]:
```

Type **Y** to download and apply the update — RustBook restarts itself when it is ready. Type **N**
to keep the current version and start normally; it asks again on the next start. Your notes in
`data/` and your `.env` settings are left untouched.

- **Prebuilt installs** download the release archive for this platform and replace the program files
  in place.
- **Git checkouts** compare with GitHub `main`; **Y** runs `git pull --ff-only`, rebuilds the web app
  and binaries, then restarts.
- Set `RUSTBOOK_SKIP_UPDATE_CHECK=1` in the environment to skip the check.

## Run from source

You need [Rust](https://rustup.rs) (stable), the WebAssembly target, the
[`wasm-bindgen`](https://crates.io/crates/wasm-bindgen-cli) CLI, and [ngrok](https://ngrok.com/download).

```bash
git clone https://github.com/VroomNASCAR/RustBook.git
cd RustBook

rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked

# one-time ngrok setup (free account)
ngrok config add-authtoken <your-ngrok-token>
```

Then start RustBook:

```bash
cargo run --release -p rustbook-share
```

(Or `make share`, which builds everything first.)

That starts the server on this machine and opens a public https tunnel, printing something like:

```
  RustBook is live at: https://rebirth-ecosystem-discard.ngrok-free.dev
```

Open that link on your iPhone, Mac, or Windows PC. The same notes appear everywhere, and edits
sync live. Leave the command running while you want the notebook reachable; press Ctrl+C to stop.

`cargo run` and `make share` use the same per-user notes folder as the desktop app (see
[Where your notebooks are saved](#where-your-notebooks-are-saved)); an old `<RustBook>/data/` folder
is imported automatically without deleting it. To build the single-file desktop executable locally:

```bash
make build-desktop   # target/release/RustBook (target/release/RustBook.exe on Windows)
# or: cargo run --release -p rustbook
```

If the web app has not been compiled yet, the share command builds it for you.

If you only want the local version (same Wi-Fi), build the web app once and start the server:

```bash
./scripts/build-web.sh
cargo run --release -p rustbook-server
```

and open http://localhost:3000. `make start` does the same.

### Keep the link the same

Free ngrok URLs change each restart. To get a stable address:

1. Reserve a domain at https://dashboard.ngrok.com/domains
2. Copy `.env.example` to `.env` and set `NGROK_DOMAIN=your-name.ngrok-free.app`
3. Run `cargo run --release -p rustbook-share` again

## Windows host (PowerShell)

These steps run RustBook on a Windows PC and share it with your iPhone, Mac, or other PCs.

### 1. Install ngrok

```powershell
winget install Ngrok.Ngrok
ngrok config add-authtoken <your-ngrok-token>
```

If `ngrok` is not recognized afterwards, reopen PowerShell.

### 2. Get RustBook and run it

**Option A — prebuilt single-file app (no Rust needed):** download
`RustBook.exe` from the
[latest release](https://github.com/VroomNASCAR/RustBook/releases/latest), put it on your Desktop (or
anywhere else), and double-click it — or run it from PowerShell:

```powershell
.\RustBook.exe
```

It opens RustBook in its own native window (with the RustBook logo as its icon) and saves notes in
`%APPDATA%\RustBook\data`. An existing `data\` folder from a `cargo run` checkout is imported
automatically. No console window stays open; close the RustBook window to stop it. When a newer
release is available, the single-file app asks whether to update, downloads it, replaces itself and
restarts.

RustBook updates itself without PowerShell or helper scripts. If Windows Defender or SmartScreen
warns about the unsigned download, choose **More info -> Run anyway**, or restore the file from
Windows Security -> Virus & threat protection -> Protection history and add an exclusion for
`RustBook.exe`. Releases can be marked as coming from a verified publisher by setting the
`WINDOWS_CERTIFICATE` (base64 `.pfx`) and `WINDOWS_CERTIFICATE_PASSWORD` repository secrets; the
release workflow signs the Windows executables automatically when those secrets are present.

Prefer the folder install? Download `rustbook-windows-x64.zip`, unzip it, open PowerShell in the
extracted `rustbook-windows-x64` folder, and run `.\rustbook-share.exe` (or `.\RustBook.exe`).

**Option B — build from source:** install the Rust toolchain and build tools once:

```powershell
winget install Rustlang.Rustup
```

When `rustup` prompts to install the Visual Studio prerequisites ("Desktop development with C++" /
MSVC build tools), accept, or install the
[Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with the
C++ workload first. Then **close and reopen PowerShell** and run:

```powershell
rustup default stable
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
```

If `cargo` is not recognized after installing, reopen PowerShell. Cargo installs programs into
`%USERPROFILE%\.cargo\bin`, which the installer adds to your PATH. Then:

```powershell
git clone https://github.com/VroomNASCAR/RustBook.git
cd RustBook
cargo run --release -p rustbook-share
```

The first run compiles the Rust crates and the WebAssembly app, which takes a minute or two.

Either way, when RustBook starts it prints:

```
  RustBook is live at: https://rebirth-ecosystem-discard.ngrok-free.dev
```

Open that link on your other devices. Leave the PowerShell window open while you want the notebook
reachable; press **Ctrl+C** to stop the server and the tunnel.

`rustbook-share` builds the web app automatically if `public\pkg\` is missing. To build it by hand:

```powershell
cargo build --release -p rustbook-web --target wasm32-unknown-unknown
wasm-bindgen --target web --out-dir public/pkg --out-name rustbook_web target/wasm32-unknown-unknown/release/rustbook_web.wasm
```

Then, for the local-only version on this PC:

```powershell
cargo run --release -p rustbook-server
```

and open http://localhost:3000. (With a prebuilt download, run `.\rustbook-server.exe` instead.)

### Windows notes

- `make` shortcuts from the Development section are optional on Windows; the `cargo` commands work
  directly in PowerShell. If you prefer `make`, run them from Git Bash or WSL.
- Settings in `.env` work the same way:

  ```powershell
  Copy-Item .env.example .env
  notepad .env
  ```

  Set `NGROK_DOMAIN=your-name.ngrok-free.app` to keep the link the same across restarts.
- `rustbook-share` binds the local server to `127.0.0.1`, so Windows Firewall does not need an
  inbound rule when you use the ngrok link. To open the local server to other devices on your
  Wi-Fi, set `HOST=0.0.0.0` in `.env` and allow the server through Windows Firewall when prompted.
- Your notes are saved as JSON files in `%APPDATA%\RustBook\data` (existing `data\` folders from older runs are imported automatically and left in place).

## Use it on more than one device

Every device must open the **same link**, including the same `?space=...` part. The link is the
notebook. If a device opens the plain address instead of your link, it creates a brand new, separate
notebook, so it will look like notes are not syncing.

The app asks before creating a new notebook. Press **Cancel** and open your shared link instead.

- **New note** creates an empty note at the top of the list.
- Type a title and body; it autosaves (also Ctrl/Cmd+S).
- **Copy** puts the whole note on your clipboard.
- **Share & sync** shows the QR code and private link for your other devices.
- **Delete** removes the note on every device, after a confirmation.

## Security model

RustBook has no accounts. The unguessable space ID in the link is the access control, so treat the
link like a password.

What the app does to protect you:

- Space IDs are 144 random bits (OS/browser cryptographic randomness), not guessable names.
- Note text is always escaped before it is rendered, so a note cannot inject HTML or scripts.
- The server sends a strict Content-Security-Policy (same-origin scripts, styles, connections and
  images, plus `'wasm-unsafe-eval'` for the compiled Rust/WebAssembly app), `X-Content-Type-Options: nosniff`,
  `X-Frame-Options: DENY` (no clickjacking) and `Referrer-Policy: no-referrer`.
- Static file paths are resolved and confined to the public folder, so `../` cannot read other files.
- Request bodies are capped at 1 MB, operations per request at 100, note bodies at 50,000 characters,
  and titles at 120.
- New notebook creation is capped with `MAX_SPACES` (default 500) and open event streams with
  `MAX_STREAM_SUBSCRIBERS` (default 200).
- Operations are validated before they touch a notebook, and each op carries a timestamp so edits from
  two devices merge instead of one overwriting the other.

What it does not do: encrypt notes at rest or authenticate users. RustBook is built to run on your
own computer, so it does not rate-limit requests; if you expose it to the internet, anyone with the
link can read and edit it. If that is not acceptable for your notes, add authentication in front of
it (for example a reverse proxy with basic auth) or keep it on a private network. Reports are welcome
via GitHub issues; please do not post a working exploit for a link you found in public.

On iPhone you can add the page to your Home Screen; on desktop you can install it from the browser menu.

## Development

```bash
make build          # compile the WebAssembly app and all native binaries, including `RustBook`
make build-desktop  # only the single-file desktop app (target/release/RustBook)
make test           # cargo test --workspace
make start          # local server only
make share          # server + public ngrok tunnel
make desktop        # build and launch the single-file desktop app
make build-web      # only rebuild the browser app into public/pkg/
make clean
```

Without `make`:

```bash
./scripts/build-web.sh
cargo build --release -p rustbook-server -p rustbook-share
cargo test --workspace
```

On Windows, use the PowerShell commands in [Windows host](#windows-host-powershell) (`make` and the
`.sh` script need Git Bash or WSL).

Layout:

- `crates/core/` – shared logic: note/space model, operations, validation, migration, seeding
  (compiled into both the server and the browser app, so the rules exist once)
- `crates/server/` – HTTP + SSE server (axum/tokio), JSON API, static files
- `crates/web/` – browser app compiled to WebAssembly (wasm-bindgen + web-sys)
- `crates/share/` – starts the server and the ngrok tunnel (macOS, Linux, Windows)
- `crates/desktop/` – single-file desktop app (`RustBook`, `RustBook.exe` on Windows): embeds the
  web app and assets, opens your saved notebook in a native window with the RustBook icon, and shares
  the persistent notes folder
- `public/` – static assets: HTML, styles, manifest, service worker, `boot.js`, icons, and the
  compiled WebAssembly bundle in `public/pkg/` (generated, gitignored)
- `assets/` – logo, banner, and source images used by the README
- `scripts/build-web.sh` – builds the WASM app into `public/pkg/`
- `crates/*/tests/` – API and sync tests

Notes are stored as JSON files in the per-user notes folder above (an old `data/` folder is imported automatically). The browser app keeps a local cache and a
queue of pending edits in `localStorage`, so edits made offline sync when you reconnect.

## License

MIT. QR codes are generated by the Rust [`qrcode`](https://crates.io/crates/qrcode) crate
(MIT/Apache-2.0).
