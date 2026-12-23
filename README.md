# Reminder: perhaps you no longer need this software

<img width="1015" height="244" alt="image" src="https://github.com/user-attachments/assets/3770389e-b2db-4b68-af1e-7bf4a5ff5ced" />


<p align="center">
  <img src="src-tauri/icons/logo.svg" alt="Codex Switcher" width="128" height="128">
</p>

<h1 align="center">Codex Switcher</h1>

<p align="center">
  A Desktop Application for Managing Multiple OpenAI <a href="https://github.com/openai/codex">Codex</a> Accounts<br>
  Easily switch between accounts, monitor usage, schedule warm-ups, and stay in control of your quota
</p>

<div align="center">

[![](https://dcbadge.limes.pink/api/server/4QzyJTC3S)](https://discord.gg/4QzyJTC3S)

</div>

## Features

- **Multi-Account Management** – Add, rename, mask, import, export, and manage multiple Codex accounts in one place
- **Quick Switching** – Switch between accounts from the main window, native tray menu, or tray popup while preserving rotated ChatGPT sessions
- **Usage Stats** – View account usage stats for OAuth accounts, including lifetime tokens, daily buckets, streaks, activity insights, and top integrations
- **Manual Reset Credits** – See available manual reset credits beside each account plan badge, with the closest expiry highlighted as it approaches
- **Automatic Warm-Up** – Warm up one account or all accounts manually, after each 5-hour reset window, or at specific scheduled times of day
- **System Tray Controls** – Use the tray popup to switch accounts, inspect quota and active-account stats, refresh usage, open the main window, or quit the app
- **Tray Display Modes** – Choose between the app icon with session percentage, a text-only hourly/weekly percentage display, or a hidden tray icon
- **macOS Dock Control** – Keep Codex Switcher in the Dock or run it as a menu bar only app, with a first-close prompt and a tray fallback
- **Rate-Limit Monitoring** – View real-time 5-hour session and weekly usage, reset timing, credits, and subscription expiry
- **Blocked Switch Recovery** – Detect running Codex sessions and offer to close recognized Desktop apps before retrying the switch
- **Conversation Recovery** – Optionally continue quota-stopped chats and running macOS and Windows chats interrupted by account switching
- **Dual Login Mode** – Authenticate with ChatGPT OAuth or import existing `auth.json` files

## Installation

### Download a Release

The easiest way to install Codex Switcher is from the latest GitHub release:

[Download the latest release](https://github.com/Lampese/codex-switcher/releases/latest)

Choose the file for your platform:

- **macOS Apple Silicon:** `Codex.Switcher_*_aarch64.dmg`
- **macOS Intel:** `Codex.Switcher_*_x64.dmg`
- **Windows:** `Codex.Switcher_*_x64-setup.exe` or `Codex.Switcher_*_x64_en-US.msi`
- **Linux Debian/Ubuntu:** `Codex.Switcher_*_amd64.deb`
- **Linux AppImage:** `Codex.Switcher_*_amd64.AppImage`
- **Linux RPM:** `Codex.Switcher-*-1.x86_64.rpm`

> **macOS:** current release builds are not Apple-notarized. If macOS says the
> app is damaged, move it to `/Applications` and remove the quarantine flag:
>
> ```bash
> sudo xattr -dr com.apple.quarantine "/Applications/Codex Switcher.app"
> open "/Applications/Codex Switcher.app"
> ```

### Auto Updates

Codex Switcher checks the latest GitHub release on startup. When a newer signed
update package is available, the app shows an update prompt and can install it
from inside the app.

### Build from Source

#### Prerequisites

- [Node.js](https://nodejs.org/) (v18+)
- [pnpm](https://pnpm.io/)
- [Rust](https://rustup.rs/)

```bash
# Clone the repository
git clone https://github.com/Lampese/codex-switcher.git
cd codex-switcher

# Install dependencies
pnpm install

# Run in development mode
pnpm tauri dev

# Build for production
pnpm tauri build
```

> **Windows:** the `pnpm tauri` script runs through a POSIX shell wrapper
> (`sh ./scripts/tauri.sh`) and will not work in PowerShell/CMD. Use the
> `tauri:win` script instead: `pnpm tauri:win dev` and `pnpm tauri:win build`.

The built application will be in `src-tauri/target/release/bundle/`.

### Run the Dashboard in a Browser

You can also serve the built dashboard over HTTP instead of opening the Tauri shell.

```bash
# Build the frontend and start the web server on 0.0.0.0:3210
pnpm lan
```

Optional environment variables:

- `CODEX_SWITCHER_WEB_HOST` to override the bind host
- `CODEX_SWITCHER_WEB_PORT` to override the port

The browser dashboard serves the same UI and backend actions through `/api/invoke/*`, which makes it usable over LAN, Tailscale, or a remote host tunnel when you expose the chosen port safely.

## Usage and Reset Credits

Codex Switcher shows two kinds of account usage information:

- **Rate limits** – the account card shows the current 5-hour and weekly limit
  windows, remaining percentage, reset timing, credit balance, and subscription
  expiry when available.
- **Usage Stats** – ChatGPT OAuth accounts can expand the **Usage
  Stats** panel to view stats such as lifetime tokens,
  today, last 7 days, last 30 days, streaks, longest task, token activity,
  reasoning/activity insights, and most-used integrations. The active account
  opens this panel by default; other accounts keep it collapsed until needed.
- **Manual reset credits** – OAuth accounts with available reset credits show a
  compact badge next to the plan badge. It includes the available count and the
  closest expiry date, hides zero-count results, and turns amber within 10 days
  or red within 3 days of expiry.

The tray popup also includes compact active-account stats for today and
the last 7 days, while keeping the normal rate-limit refresh flow separate.

## Safe Account Switching

Switcher manages file-backed API key and standard ChatGPT OAuth logins in
`$CODEX_HOME/auth.json` (usually `~/.codex/auth.json`). Use
`cli_auth_credentials_store = "file"` in the Codex home's `config.toml`.
Switcher refuses non-file modes it detects there, including `auto`,
`keyring`, and `ephemeral`. It cannot inspect credential storage selected through managed
configuration or runtime overrides. Auth files managed through symbolic links
or containing unsupported authentication modes are also refused.

The active account follows the login Codex actually has on disk. Selecting a
saved account explicitly can restore it after signing out. Desktop usage checks
can renew an expired, independently saved login. Codex handles renewal of its
active login. Scheduled warm-ups and LAN usage checks use existing access tokens.
Before replacing a login, Switcher preserves a newer generation it can reliably
associate with a saved account.
If credentials cannot be attributed safely, sign in again and add the fresh
login.

Close independent Codex terminals, background sessions, and IDE app-servers
yourself before changing the live login. Switcher can offer to close and reopen
a recognized Desktop app. On Unix it checks processes owned by the current
user. On Windows it checks the current desktop session. It uses Codex's `auth.lock` for the final file
comparison and replacement. That lock covers local writes, while a token
exchange can still be in flight in another client or on another machine.

If a refresh has an uncertain outcome, Switcher pauses retries for that grant.
Sign in again to replace a saved login after an uncertain or terminal refresh
failure. If a local credential write was interrupted, select the affected
account again with the same Codex home to finish the update. Use **Repair
login** on the active card or select the account again in the tray. A sudden stop can
leave a private `.credentials-*.tmp` file beside the destination. Treat any
such file as credential material.

Full and slim exports contain usable credentials. Keep them private and export
only for migration. Switcher refuses backups with blocked grants or an
unfinished credential update. Choose the full format to retain workspace and
login metadata. Refreshing a restored login can rotate a token still held by
another installation. A saved backup can become obsolete after a rotation.
Incomplete slim imports stay on the machine where they started.

If a legacy slim import receives a replacement refresh token without an ID
token, Switcher retains the replacement privately. Import the original
auth.json containing that slim export's refresh token into the same Switcher
installation to finish the import without another exchange. If the original
file is unavailable, sign in again to add a fresh login.

If an older Codex Switcher version already saved an invalid refresh token, use
**Re-login** on that card to renew it in place, or remove and re-add it once. An
invalidated token cannot be recovered locally.

### Re-login after an authentication error

ChatGPT account cards show **Re-login** for terminal refresh-token failures (`invalid_grant`, `refresh_token_reused`, `refresh_token_expired`, `refresh_token_invalidated`, or a missing refresh token); transient 401 and network errors ask you to retry first. Open **Re-login**, select **Start re-login**, and open the login link in your browser. Sign in with the original account and choose the same workspace. Switcher updates that saved account and refreshes usage while keeping its name, ID, and preferences. A different account or workspace is rejected.

For the active account, close Codex (including terminal sessions) or switch to another account first. If Codex is signed in to a different account than the active one in Switcher, re-login is refused so that login is not overwritten. Switcher checks this again before saving so a running Codex process cannot overwrite the renewed credentials. Inactive accounts can be renewed while Codex stays open. Cancelling before the login finishes leaves the saved credentials unchanged. API-key accounts do not use this OAuth flow.

On Windows, when Switcher force-closes and reopens Codex, it tries to restore the window’s position and size. Minimized windows reopen normally or maximized by default. Enable **Keep Codex minimized on restart** in Settings to keep them in the taskbar during manual and automatic switches.

When a switch needs to close Codex, enable **Auto-resume interrupted conversations after switching** in Settings or the close-and-switch confirmation dialog. Recovery scans local session logs modified in
the last 24 hours, excludes internal subagent sessions, and queues `Continue the previous task.` for up to 32
conversations whose latest failure has the `usage_limit_exceeded` error code
or a message beginning with “You've hit your usage limit.” It skips conversations
already continued, completed, or cancelled, and ignores error text quoted in
chat messages or tool output. On macOS and Windows, it also captures unfinished chats whose logs
are open in the Codex process tree before closing. Chats waiting for input or approval
are excluded, and log changes are rechecked before delivery. Explicit aborts are
never resumed, even if emitted during shutdown. If Windows file ownership cannot
be verified, Switcher reports the error before closing Codex. Platforms without
file ownership detection retain quota-error recovery. It is off by default and requires a Codex CLI
supporting `codex queue` and a desktop app registered for `codex://` links.
Enable desktop reopening as well. After a successful reopen, Switcher opens each
queued conversation and waits up to 60 seconds for its recovery message in a new turn;
queue acceptance alone is not reported as success. The entire recovery run is capped
at two minutes, with live progress in the main window. Results stay visible until
dismissed, listing every conversation that needs attention with an **Open conversation**
button. Conversations not attempted before the limit are listed too; pending messages
and their receipts are kept to prevent duplicate continuations. A failed or timed-out delivery
is shown in the result. Each continuation includes a unique recovery marker, so
unrelated turns cannot confirm it. If the CLI fails or times out before confirming
queue acceptance, delivery is reported as unknown and requires queue inspection
before resubmitting. Unconfirmed deliveries are remembered across Switcher
restarts, so retrying opens the pending chat without adding another continuation.
Recovery receipts retain safe CLI exit-status or 10-second timeout details across retries. CLI output is not stored. Older receipts remain readable but may lack those details. User-created forks remain eligible for recovery.
This flow applies to switches through the main window that close and reopen Codex;
tray-only switches and switches made while Codex is already closed do not run it.

## Automatic account switching

Enable **Auto-switch when quota runs out or sign-in fails** in Settings. It is
off by default. Desktop Switcher checks once a minute. Quota is exhausted at
100% of either reported usage window. Accounts with available credits remain
usable. A confirmed terminal failure of the live refresh grant can trigger
failover immediately. Local access expiry or a 401 triggers failover only
after fresh checks at least one minute apart for the same login. An unresolved
refresh, unknown quota, rate limiting, or a service outage leaves the current
account selected.

Switcher checks saved ChatGPT accounts in order, starting after the current
account and wrapping around. It verifies capacity before switching and skips
API-key accounts. It rechecks the source before acting so a manual switch,
quota reset, or restored sign-in cancels the automatic decision. Failed
candidates are checked with bounded delays and rejoin when a usage check
succeeds. The check also runs with an API key active or no saved login active.
Automatic checks can renew expired, independently saved logins. Codex handles
renewal of its active login. All saved accounts remain available for manual renewal.

When every active Codex session is a supported desktop app, enabling this setting
permits automatically closing, switching, and reopening without the manual
confirmation dialog, even when manual reopening is disabled, and preserves
conversation recovery when **Auto-resume interrupted conversations after switching**
is enabled. Closing is graceful unless **Force close** was explicitly selected in
Settings. Unsaved work may be lost. If Codex is already closed, only the account
changes. If any non-desktop session (such as a terminal CLI session) is also
running, automatic switching pauses and leaves all running processes alone.

The main window shows monitoring, no-capacity, success, and failure status, with a
**Turn off auto-switch** button. A five-minute cooldown applies to quota
switches after a successful switch and to all automatic switching after a switch
fails. Sign-in failures can trigger a switch during the quota cooldown. Switcher
serializes checks and switches from the main window. A manual switch can cancel
a check before automatic switching starts. Turning off the setting before
activation cancels the switch and reopens any desktop that Switcher already
closed, using its captured identity. If activation may have written credentials,
Switcher asks you to review the login before reopening. A committed switch
remains in effect if reopening fails. Conversation recovery runs after a
successful reopen for eligible quota-stopped or interrupted sessions. Completed
turns that ended in an authentication error require manual continuation.
Quota requests time out after 15 seconds. Quitting Switcher stops monitoring.
On macOS 14+, background suspension is disabled for the
main window so tray mode can keep monitoring. Hidden-window timing on older macOS
and Windows is platform-dependent and has not been runtime-verified.

## macOS Dock and Menu Bar Mode

On macOS, Codex Switcher can either stay visible in the Dock or live only in the
menu bar. The first time you close the main window, the app asks which behavior
you want and lets you choose whether to show that prompt again.

You can change the same setting later from the tray popup or from the native
tray menu under **Dock Icon**. If you choose **Menu Bar Only**, the app keeps a
visible tray item so you can always reopen the main window or switch back to
Dock mode.

## Warm-Up

A warm-up sends one minimal request to an account so its current usage window
has activity before you need it.

- **Manual** – warm up a single or all accounts, from the main window or tray menu.
- **Automatic** – when enabled (per account or for all), the app tracks the
  5-hour window when available and warms it after each reset, as long as the
  weekly limit isn't exhausted. If only the weekly window is available, it
  warms once after the weekly reset and automatically returns to the 5-hour
  schedule if that window reappears.
- **Timed** – pick specific times of day (e.g. `08:00`, `13:00`, `18:00`) from
  the **Timed** control in the main window. At each time the app warms all
  accounts (skipping any whose weekly limit is exhausted), so you control when
  your 5-hour windows start instead of letting them drift.

Timed warm-up checks the schedule every 30 seconds, runs each configured minute
only once per day, and skips missed times if the machine was asleep instead of
warming accounts late.

On macOS you can keep the machine awake with the built-in `caffeinate` command,
which stops automatically when the app quits:

```bash
caffeinate -i -w "$(pgrep -x 'Codex Switcher')"
```

## Disclaimer

This tool is designed **exclusively for individuals who personally own multiple OpenAI/ChatGPT accounts**. It is intended to help users manage their own accounts more conveniently.

**This tool is NOT intended for:**

- Sharing accounts between multiple users
- Circumventing OpenAI's terms of service
- Any form of account pooling or credential sharing

By using this software, you agree that you are the rightful owner of all accounts you add to the application. The authors are not responsible for any misuse or violations of OpenAI's terms of service.

## Versioning

Use the version bump helper to keep app versions in sync across Tauri, Cargo, and the frontend.

```bash
# Exact version
pnpm version:bump 0.2.1

# Semver bumps
pnpm version:patch
pnpm version:minor
pnpm version:major

# Prepare a release commit and tag
# This prompts for a short release note and runs the version bump first.
pnpm release patch

# Prepare and push a release
# The tag stores the release note for the in-app update prompt.
pnpm release patch -- --push

# For non-interactive use, pass the note explicitly.
pnpm release patch -- --push --note "Fixed account switching issues"
```
