# Reminder: perhaps you no longer need this software

<img width="1015" height="244" alt="image" src="https://github.com/user-attachments/assets/3770389e-b2db-4b68-af1e-7bf4a5ff5ced" />


<p align="center">
  <img src="src-tauri/icons/logo.svg" alt="Codex Switcher" width="128" height="128">
</p>

<h1 align="center">Codex Switcher</h1>

<p align="center">
  A Desktop Application for Managing Multiple OpenAI <a href="https://github.com/openai/codex">Codex</a> Accounts, Claude Accounts (Beta) and a Google Antigravity / Gemini Account (Beta)<br>
  Easily switch between accounts, monitor usage, schedule warm-ups, and stay in control of your quota
</p>

<div align="center">

[![](https://dcbadge.limes.pink/api/server/4QzyJTC3S)](https://discord.gg/4QzyJTC3S)

</div>

## Features

- **Multi-Account Management** – Add, rename, mask, import, export, and manage multiple Codex accounts in one place
- **Claude Accounts (Beta)** – Switch between accounts of Claude Desktop and Claude Code, keep your Claude Code chats, watch the 5-hour and weekly limits, and warm accounts up, see [Claude Accounts](#claude-accounts-beta)
- **Antigravity (Beta)** – Watch the limits of the account signed in to Google Antigravity and warm it up by hand, automatically or at set times. Switching accounts is not available yet, see [Antigravity](#antigravity-beta)
- **Quick Switching** – Switch between accounts from the main window, native tray menu, or tray popup while preserving rotated ChatGPT sessions
- **Usage Stats** – View account usage stats for OAuth accounts, including lifetime tokens, daily buckets, streaks, activity insights, and top integrations
- **Manual Reset Credits** – See available manual reset credits beside each account plan badge, with the closest expiry highlighted as it approaches
- **Automatic Warm-Up** – Warm up one account or all accounts manually, after each 5-hour reset window, or at specific scheduled times of day
- **System Tray Controls** – Use the tray popup to switch accounts, inspect quota and active-account stats, refresh usage, open the main window, or quit the app
- **Startup** – In desktop settings, launch at login and start minimized to the tray are independent options. Both default to off. If the tray is hidden, startup still shows the main window.
- **Tray Display Modes** – Show the usage next to the app icon, the usage alone, or no tray icon. On macOS and Linux, choose which apps (`GPT 88% · CLD 96% · AGY 70%`) and which limits it shows
- **macOS Dock Control** – Keep Codex Switcher in the Dock or run it as a menu bar only app, with a first-close prompt and a tray fallback
- **Rate-Limit Monitoring** – View real-time 5-hour session and weekly usage, reset timing, credits, and subscription expiry
- **Blocked Switch Recovery** – Detect running Codex sessions and offer a force-close flow before retrying the account switch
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

For Linux AppImages, use `pnpm tauri build` so the project's packaging script
runs before signing. The AppImage uses the host's GLib, Wayland and GStreamer
libraries with the bundled WebKit. GTK selects the session backend unless you
set `GDK_BACKEND`. On minimal desktops, install the system GStreamer base plugins
or use the native package to install dependencies.

### Run the Dashboard in a Browser

Run `pnpm lan` and open [the local dashboard](http://127.0.0.1:3210).
By default, `codex-web` listens only on `127.0.0.1:3210`. Local clients
can manage accounts and processes without signing in unless you set a token.
Set one on shared machines.

| Environment variable | Purpose |
| --- | --- |
| `CODEX_SWITCHER_WEB_HOST` | Bind address, default `127.0.0.1` |
| `CODEX_SWITCHER_WEB_PORT` | HTTP port, default `3210` |
| `CODEX_SWITCHER_WEB_TOKEN` | Shared [Bearer token](https://www.rfc-editor.org/rfc/rfc6750.html#section-2.1), required for every non-loopback bind |

For remote access, generate a long random token in a password manager
(for example, 64 random hex digits). Set it on the server even when
forwarding a loopback port. In Bash or Zsh, enter it at a hidden prompt
to keep it out of shell history.

```bash
(
  printf 'Enter dashboard token '
  read -rs CODEX_SWITCHER_WEB_TOKEN
  echo
  export CODEX_SWITCHER_WEB_TOKEN
  pnpm lan
)
```

**Use an encrypted tunnel or a TLS-terminating proxy.** The server itself
speaks plain HTTP. Keep its port off untrusted networks. For example,
keep the default bind address and run
`ssh -N -L 127.0.0.1:3210:127.0.0.1:3210 user@server` on your client.
A reverse proxy must preserve the original `Host` (including any non-default
port) and forward `Authorization` without logging it.

Enter the token on the unlock screen. Switcher keeps it in page memory.
Choose **Menu → Lock dashboard** or reload the tab to clear it. Restart
the server with a new token to revoke the old one.

API clients must send JSON with `Content-Type: application/json` to
`POST /api/invoke/{command}`. When configured, send the token in
`Authorization: Bearer <token>`, never in the URL. Use `GET /api/session` to
check access. `GET /api/health` remains public and returns only a liveness
check. Requests are limited to 2 MiB. The browser splits encrypted backups
up to 8 MiB into smaller requests, with one active upload at a time.

### OAuth in Docker or over SSH

The OAuth callback normally listens on `127.0.0.1`. Switcher tries 1455,
then 1457. If both fail, check the two reported OS errors. On Windows,
`netsh interface ipv4 show excludedportrange protocol=tcp` lists reserved
ranges that can cause error 10013.

In a container, set `CODEX_SWITCHER_OAUTH_HOST=0.0.0.0` and publish
`-p 127.0.0.1:1455:1455 -p 127.0.0.1:1457:1457`. The browser returns to
its own loopback address. If the browser runs on another machine, also
forward both ports over SSH with `-L 1455:127.0.0.1:1455 -L 1457:127.0.0.1:1457`.
Keep the port numbers unchanged. The dashboard has its own separate bind
address and token. Finish the login within five minutes or request a new link.

### Import one or more Codex accounts

Choose **Account → Add Account → Import File → Browse** on the desktop or
the Web. Select one or more Codex `auth.json` files. With a single file you
can supply a name. If that name is taken, Switcher offers **Replace login**
only when both the ChatGPT user and workspace match. Confirmation expires
after five minutes. The existing ID, name and visibility settings stay intact.

A batch uses the names derived from the files. It skips duplicate names,
continues past invalid files and reports which files failed. Importing a
batch leaves the current Codex login unchanged.

### Portable encrypted backups

Use **Account → Export Full Encrypted File** to create a v2 backup. Choose
a unique passphrase, confirm it and store it separately. You need the same
passphrase, including any leading or trailing spaces, to import the file on
another device. Switcher does not save the passphrase. On the Web, the server
performs encryption and decryption, so use an encrypted connection.

**Import Full Encrypted File** also accepts older v1 files with the passphrase
left blank. Re-export legacy backups as v2. Import skips duplicate names
and IDs and keeps the current login. A wrong passphrase or damaged file
leaves the account list untouched.

## Recovering the Codex account list

The desktop app and `codex-web` coordinate writes when they share the same
home directory. Before replacing a changed account list, Switcher keeps the
previous valid copy in `~/.codex-switcher/accounts.json.bak`. The first save
has no previous version to keep.

If Switcher cannot parse `accounts.json`, choose **Recover accounts** to
review the source and number of accounts, then **Confirm restore**. Without
a backup, Switcher can still offer a complete JSON object followed by stray
bytes from an older write. It cannot reconstruct a truncated account. If
neither source is usable, keep the original, close both Switcher clients,
and restore a known good copy on the machine running Switcher.

Recovery saves the damaged file as `accounts.json.corrupt-<id>` and leaves
the current Codex login alone. You may need to sign in again. These local
copies contain credentials and may include recently removed accounts. Keep
them private and never attach them to an issue.

## Interface language

In Settings, choose a language or follow the system language.
New installations follow the system. Existing installations stay in English
until you change the setting. The browser dashboard remembers its own choice.
Changing language keeps the device’s date, number and time zone settings.
**Time format** is independent of the interface language. Quota resets and
credit expiry times can follow the system clock or use 12- or 24-hour time.

### Adding a language

Add **one JSON file** under [`src/i18n`](src/i18n), named with a canonical
language tag such as `ja.json` or `pt-BR.json`. Run `pnpm i18n:new ja` to
create a blank template, or start with a few messages in `src/i18n/ja.json`.

```json
{
  "Settings": "設定",
  "Language": "言語",
  "Quit": "終了"
}
```

Keep the English keys exactly as written, including spaces. Preserve
placeholders such as `{0}` and `{1}` in any order. Missing or empty translations
use English. Run `pnpm test`, then rebuild the app or restart `pnpm tauri dev`.
The desktop and Web interfaces, tray, native menus and browser sign-in result
page all use this file. The sign-in page follows the browser opening the link.

The filename supplies the saved language code. A file such as `ja.json`
also matches `ja-JP`. More specific files take precedence. Language names
come from the platform. For variants, see [`zh-CN.json`](src/i18n/zh-CN.json)
for optional overrides. `$name` is the native name, `$displayTag` selects the
name shown in other languages, and `$aliases` lists additional matching tags
separated by spaces. A bare alias matches only that tag.

## Usage and Reset Credits

Codex Switcher displays usage and reset information for each account.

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

### Optional automatic resets

Open the reset badge (or **Auto-reset off**) on a saved ChatGPT account.
**Use resets in the last minute before expiry** is off by default for every
account. Enabling it authorizes Switcher to spend that account's eligible
manual reset credits even if you have quota left. It does not activate when
you run out of quota. Switch it off in the same menu at any time.

Keep the desktop app or Web server running with an accurate clock. Switcher
rechecks each known expiration during its final minute. It skips credits
without a confirmed ID, eligible status or expiration. The menu shows the
last result for 24 hours. A timeout after submission leaves the result
unconfirmed. Switcher will not submit the same credit again. Check your
account before taking further action. If you change users or workspaces,
review the setting and opt in again.

The tray popup also includes compact active-account stats for today and
the last 7 days, while keeping the normal rate-limit refresh flow separate.

## Claude Accounts (Beta)

The **Claude** tab does for Claude accounts what the app does for Codex: switch
between them, watch their limits and warm them up. It works with Claude Desktop
and with Claude Code in the terminal.

> **Beta:** this part is new. If something does not work, please open an issue
> and mention your system and whether you use Claude Desktop, Claude Code or both.

What works where:

- **macOS and Windows** – Claude Desktop and Claude Code, from the main window and
  the tray popup
- **Linux** – Claude Code in the terminal, from the main window

### Adding accounts

An account that is signed in to Claude Desktop or Claude Code on this computer
shows up on its own. For another one, open **Account → + Add Account**:

- **Fresh Sign-In** – signs Claude Desktop out on this computer only, so that you
  can sign in with the other account and save it. The accounts you already saved
  stay valid.
- **Current Session** – saves the account that is signed in right now. To add an
  account for the terminal, run `claude` and use `/login` first. When Claude
  Desktop and the terminal use different accounts, both are saved and the name you
  enter goes to the one in Claude Desktop.
- **Import File** – reads a Claude Code credentials file. Its sign-in is renewed
  right away, so the file may stop working and another computer that uses it may
  have to sign in again. Keep the file as safe as a password.

### Switching

- Select **Switch** on a card, or the account in the tray popup. This changes the
  sign-in of Claude Desktop, of Claude Code, or of both, depending on what is
  saved for the account. The card shows the state of each.
- Claude Desktop has to be closed when its own sign-in changes. The app offers to
  close it, switch, and open it again.
- Claude Code in a terminal is never closed and does not get in the way of a
  switch. The header counts it separately, for example
  `1 Claude running · 1 in terminal`.
- How Claude is closed and whether it opens again follows your choices for Codex.
  Settings has separate ones for Claude if you want something else. It shows the options
  of the tab that is selected.

### Keeping your Claude Code chats

Claude Desktop keeps the chat list of its Code tab per account. Switching Claude
Desktop copies the list to the account you switch to, so you can go on with the
same chats.

- Titles, project paths and the conversations on this computer are then available
  there, from all saved accounts. An account you just added gets them the next
  time you switch to it.
- Deleting a chat only deletes it in that account. A chat stopped by the switch
  does not go on by itself. Projects and scheduled tasks are not copied.
- **Keep Claude Code chats when switching Claude accounts** in Settings turns this
  off. Chats that were copied before stay.

### Limits

- Each card shows the plan, the 5-hour and weekly limits and when they reset. While
  the Claude tab is open, they are read about every five minutes and when a 5-hour
  window resets, and less often after a failed attempt.
- On macOS and Linux, the text next to the tray icon includes the Claude account in
  use. With a Codex and a Claude account in use, it shows the 5-hour limit of each,
  for example `GPT 88% · CLD 96%`. Settings lets you choose other limits, and the apps
  that are shown or only the one whose tab is selected.
- Claude does not let the app read the limits of some accounts. Their card says so.
  Switching to them works all the same.

### Warm-up

- **Manual** and **Auto** (after each 5-hour window) work for one account or for all.
- **Timed** warms up all saved Claude accounts at the times you set.

A warm-up sends one short message with the account's own sign-in, which counts
towards its limits. An account is skipped when its latest reading shows an open
window or a used-up week, or when its limits cannot be read.

### Codex only, for now

Usage stats, reset credits, switching on its own when the quota runs out, and
continuing interrupted chats are not available for Claude accounts.

## Antigravity (Beta)

The **Antigravity** tab shows the limits of the account that is signed in to Google
Antigravity and can warm it up. **Switching between Antigravity accounts is not
available yet.** To use another account, switch in Antigravity itself.

Limits and warm-up go through `agy`, Google's own Antigravity CLI, which has to be
[installed](https://antigravity.google/docs/getting-started). The app runs it
unmodified in its documented
[headless mode](https://antigravity.google/docs/cli/headless), which
[Google's terms](https://antigravity.google/terms) allow for use from other programs.
`agy` uses its existing sign-in and contacts Google. The app itself does not. It shows
the account's email and limits from the output of `agy`.

- **Limits** – the 5-hour and weekly limits of the Gemini models, and of the Claude
  and GPT models inside Antigravity. Nothing is read until you select **Read usage**,
  or ↻ in the tray popup. After that they are read about every five minutes while the
  tab is open.
- **Warm-up** – by hand, automatically after each 5-hour window, or at the times you
  set. It sends one short message to a Gemini model, and to a Claude or GPT model only
  if you choose that too. Nothing is sent when the window is already open or the weekly
  limit is used up. It needs a personal Google plan.
- **Right after a reset**, Antigravity can show an unused window as open for a while.
  Automatic warm-up then looks again every 15 minutes, for up to an hour.
- **Tray** – on macOS and Windows, the popup shows the same limits, and reads them again
  when they are older than five minutes. On macOS and Linux, the text next to the tray
  icon includes Gemini's limits (`AGY`) for up to ten minutes after each reading.
- **Close and open** – the header shows whether Antigravity is running and can close or
  open it, on macOS and Windows.

## Command line

Use the main executable without opening a window. On macOS the executable is
`/Applications/Codex Switcher.app/Contents/MacOS/codex-switcher`.

```sh
codex-switcher list
codex-switcher switch "Work account"
```

`list` marks the selected Codex account with `*`. Masked names appear as
`[hidden]`. Use the full local account ID from the first column or an exact
name to switch. The same running-process checks apply as in the desktop app.
The command never prompts to close Codex. A failed switch exits with status 1
and invalid command arguments with status 2.

## Safe Account Switching

ChatGPT can replace an OAuth refresh token after using it. Once replaced, the
older token may no longer be accepted. Before Codex Switcher writes another
account to `~/.codex/auth.json`, it now saves the latest tokens from the account
that is currently active. Switching back therefore restores the current session
instead of an older snapshot.

Token refreshes and account switches are serialized so a background refresh
cannot finish late and overwrite the account you just selected. Codex Switcher
also avoids refreshing the active account while Codex or ChatGPT is running;
close the running app before switching accounts.

If an older Codex Switcher version already saved an invalid refresh token, use
**Sign in again** on that card to renew it in place, or remove and re-add it once. An
invalidated token cannot be recovered locally.

### Sign in again after an authentication error

When a saved ChatGPT login expires, choose **Sign in again** on the account card,
select **Generate Login Link** and open the link. Sign in as the original user in
the same workspace. Your saved name, ID and preferences stay intact.

If a manual switch failed because the login expired, Switcher offers the
same sign-in flow and retries that switch once after successful renewal.
It checks again for running Codex sessions and changes to the original
login. A blocked retry leaves the renewed account saved for later use.
Temporary failures such as a network error or rate limit do not start this
flow. A missing refresh token or a terminal error such as `invalid_grant`,
`refresh_token_reused`, `refresh_token_expired` or `refresh_token_invalidated`
requires a fresh sign-in.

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
queue acceptance alone is not reported as success. An interrupted active Goal resumes
when its thread opens. For a quota-limited Goal, Switcher first reactivates the existing
Goal through Codex's app server while Desktop is closed. Switcher checks for a new Goal
turn and reports when it cannot verify one. If Switcher cannot confirm that the
temporary server has exited, it leaves Desktop closed. On macOS and Linux,
a direct native Codex launch can time out or disconnect without blocking
Desktop once the helper process group is gone. Switcher trusts native binaries
in the standard Codex and ChatGPT application bundles and Homebrew Codex cask
locations after resolving symlinks. Custom installs, scripts and unrecognized
paths are treated as possible wrappers. Only possible wrappers require
checking for new app servers and a completed protocol exchange, because a
wrapper can start its server outside that group. Check for a remaining server
before reopening Desktop manually. Older Codex rollouts without turn
attribution use message recovery. The entire recovery run is capped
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

Enable **Auto-switch when the active account runs out of quota** in Settings.
It is off by default. While the desktop Switcher is running, it checks once a
minute and confirms exhaustion at 100% of either reported usage window. Accounts
with credits available are still usable. Unknown quota and failed usage requests
never trigger switching.

Switcher checks other saved ChatGPT accounts in order, starting after the current
account and wrapping around. It verifies available quota before switching, skips
API-key accounts, and leaves the current account alone when none is available.
It rechecks the active account before acting so a manual switch or quota reset
cancels the automatic decision.

When every active Codex session is a supported desktop app, enabling this setting
permits automatically closing, switching, and reopening without the manual
confirmation dialog, even when manual reopening is disabled, and preserves
conversation recovery when **Auto-resume interrupted conversations after switching**
is enabled. Closing is graceful unless **Force close** was explicitly selected in
Settings. Unsaved work may be lost. If Codex is already closed, only the account
changes. If a terminal CLI session is also running, automatic switching pauses and
leaves all running processes alone. If switching fails after Codex closes,
Switcher tries to reopen the desktop and shows the error.

Automatic switching also waits while Codex is signed in to a different account than
the active one in Switcher, so a login made elsewhere is never overwritten.

Codex extensions in VS Code and Antigravity do not pause automatic switching. As
with a manual switch, their background Codex process is stopped after the switch so
it does not keep using the old account; a response in progress there is interrupted.

The main window shows monitoring, no-capacity, success, and failure status, with a
**Turn off auto-switch** button. A five-minute cooldown follows each switch or
error. Manual switching stays available during quota checks and is blocked only while
an automatic switch is in progress. Turning
off cancels checks before closing starts; an already-started close/switch/reopen
sequence finishes. Quota requests time out after 15 seconds. Keep Switcher running;
quitting stops monitoring. On macOS 14+, background suspension is disabled for the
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
  the **Timed** control in the main window. At each time the app warms saved
  ChatGPT accounts with available usage data and remaining weekly quota, so you control when
  your 5-hour windows start instead of letting them drift.

For Codex, the desktop app and `codex-web` share one schedule and history
in `~/.codex-switcher/auto-warmup.json`. Leave either host running. Browser
tabs and the main window can be closed. Times follow the host’s local clock.
A scheduled minute runs once per day for each account. If it coincides with
an automatic warm-up, one successful request counts for both. Missed times
are skipped. Failed requests do not count as successful warm-ups.

The host keeps existing desktop automatic settings. Browser-only choices
need to be enabled again. If you previously set times locally, open **Timed**
and choose **Use previous times** to copy them to an empty host schedule.
Check the displayed time zone before enabling it.

On macOS you can keep the machine awake with the built-in `caffeinate` command,
which stops automatically when the app quits:

```bash
caffeinate -i -w "$(pgrep -x 'Codex Switcher')"
```

## Disclaimer

This tool is designed **exclusively for individuals who personally own the OpenAI/ChatGPT and Claude accounts they add**. It is intended to help users manage their own accounts more conveniently.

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
