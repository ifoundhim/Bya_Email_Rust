<p align="center">
  <img src="docs/assets/icon-256.png" alt="Bya Mail icon" width="112" height="112">
</p>

<h1 align="center">Bya Mail</h1>

<p align="center">
  <strong>An ultra-lightweight, fast email client written in Rust.</strong><br>
  Native three-pane desktop app on GPUI · native WKWebView for HTML mail on macOS · plain Maildir ·
  Thunderbird import · CLI + TUI included.
</p>

<p align="center">
  <a href="https://ifoundhim.github.io/Bya_Email_Rust/"><strong>Website</strong></a>
  &nbsp;·&nbsp;
  <a href="https://ifoundhim.github.io/Bya_Email_Rust/benchmark.html"><strong>Benchmark dashboard</strong></a>
  &nbsp;·&nbsp;
  <a href="#benchmark">Benchmark</a>
  &nbsp;·&nbsp;
  <a href="#coverage">Coverage</a>
  &nbsp;·&nbsp;
  <a href="#build--test">Build</a>
  &nbsp;·&nbsp;
  <a href="LICENSE">MPL-2.0</a>
</p>

<p align="center">
  <a href="https://ifoundhim.github.io/Bya_Email_Rust/benchmark.html">
    <img src="docs/assets/benchmark-summary.png" alt="Benchmark: Bya Mail vs Thunderbird 162.0 — 3.1× faster to window, 26.7× smaller app bundle, 7.0× less memory at 90 s, 5× fewer processes. Click for the interactive dashboard." width="860">
  </a>
</p>
<p align="center"><sub>Click the chart for the <a href="https://ifoundhim.github.io/Bya_Email_Rust/benchmark.html">interactive benchmark dashboard</a> — 15 metrics, charts, table and method.</sub></p>

<p align="center">
  <img src="docs/assets/app-preview.svg" alt="Bya Mail in the Soft Daylight theme: accounts sidebar, sortable message list and compact reading pane with quick actions" width="860">
</p>

Bya Mail is an independent mail client written in Rust — a from-scratch
reimplementation of the mail-engine core of
[Thunderbird](https://github.com/thunderbird/thunderbird-desktop)
(`mailnews/`: IMAP, POP3, SMTP, MIME, Maildir/mbox storage, search,
address book, compose) without the Gecko/XUL runtime.

Thunderbird itself is a ~650 MB C++/JS/XUL codebase on top of Gecko.
Bya Mail re-implements its mail engine as ordinary Rust crates driven by a
CLI, a terminal UI, and a desktop GUI (GPUI — see below).
See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for
the subsystem mapping and [docs/PARITY.md](docs/PARITY.md) for what is and
is not ported.

**Trademark note:** Bya Mail is an independent project and is not affiliated with or endorsed by Mozilla. "Thunderbird" is a trademark of the Mozilla Foundation, used here only to describe compatibility and the `mailnews/` sources credited in [NOTICE](NOTICE).

## Feedback & support

- **Found a bug?** Open an [issue](https://github.com/ifoundhim/Bya_Email_Rust/issues/new/choose) with the bug report form.
- **Question, setup help or idea?** Start a [Discussion](https://github.com/ifoundhim/Bya_Email_Rust/discussions).
- **Security issue?** Report it privately via [GitHub Security Advisories](https://github.com/ifoundhim/Bya_Email_Rust/security/advisories/new) — see [SECURITY.md](SECURITY.md).
- **Contributing?** Read [CONTRIBUTING.md](CONTRIBUTING.md).

Please do not post passwords, OAuth tokens, private email addresses, or raw mailbox contents in issues or discussions.

## Benchmark

Opening a generated Inbox of 5,000 complex messages (43.6 MiB mbox;
corpus v2: plain/long quoted-text, HTML multipart/alternative, mixed with
1,760 attachments, nested multipart, encoded-word/unicode headers) with
warm caches, median of 5 runs, Bya Mail release build vs Thunderbird 162.0,
each in its own fresh profile. Apple M4 Pro, 48 GB, macOS 27.2.1 (2026-12-15).

| Metric | Bya Mail | Thunderbird 162.0 |
|---|---|---|
| Window with the Inbox | **0.25 s** | 0.78 s |
| Ready (CPU settled) | **0.26 s** | 1.75 s |
| CPU time until ready | **0.67 s** | 2.24 s |
| Memory when ready (footprint, all processes) | **185 MiB** | 750 MiB |
| Peak memory (footprint, all processes) | **188 MiB** | 750 MiB |
| Peak memory (RSS, all processes) | **111 MiB** | 835 MiB |
| Memory at 90 s (footprint, all processes) | **72 MiB** | 510 MiB |
| Memory at 90 s (RSS, all processes) | **110 MiB** | 825 MiB |
| Idle CPU, 60–90 s after launch | **0.1 %** of a core | 0.4 % |
| Disk written by 90 s | **0.0 MiB** | 1.1 MiB |
| Processes | **1** | 5 |
| Quit | **0.03 s** | 0.09 s |
| App bundle on disk | **20.8 MiB** | 554.8 MiB |
| Main executable (Thunderbird: + XUL) | **18.2 MiB** | 379.5 MiB |
| Profile on disk after the runs | **52.9 MiB** | 69.7 MiB |

Both apps are measured the same way from outside by
[`bench/bench.py`](bench/README.md): the whole process tree is sampled
with `proc_pid_rusage` every 250 ms, "ready" is the first 2 s after the
window with < 10 % of a core in use, quit is a quit Apple event to that
pid. Raw samples: [`bench/results/2026-12-15-1706.md`](bench/results/2026-12-15-1706.md).
Interactive charts and ratios: **[benchmark dashboard](https://ifoundhim.github.io/Bya_Email_Rust/benchmark.html)**.
Reproduce with `python3 bench/bench.py` (or `--quick` for a smoke test).

## Coverage

<!-- coverage:start -->
**41 of 51 items done (80%).** 40 match Thunderbird's behaviour, 1 works with open gaps, and 10 are left out. An item is one row of the ledger in [docs/PARITY.md](docs/PARITY.md): a `mailnews/` subsystem or a user-facing feature. Bya Mail ports the mail engine; Thunderbird's Gecko/XUL platform is replaced (GPUI), not ported.

```mermaid
%%{init: {"theme": "base", "themeVariables": {"pie1": "#2da44e", "pie2": "#d4a72c", "pie3": "#8c959f", "pie4": "#cf222e", "pieStrokeColor": "#ffffff", "pieOuterStrokeColor": "#ffffff", "pieSectionTextColor": "#ffffff", "pieLegendTextColor": "#8c959f", "pieTitleTextColor": "#8c959f"}}}%%
pie showData
    "Matches Thunderbird" : 40
    "Works, with open gaps" : 1
    "Left out / not yet ported" : 10
```

<details><summary>By area</summary>

| What | Matches | With gaps | Left out | Done |
|---|---:|---:|---:|---|
| Mail accounts & store: Maildir, mbox, folders, search index | 5 | 0 | 1 | `█████████████████░░░` 83% |
| MIME: parse/build, RFC 2047, HTML→text | 4 | 0 | 0 | `████████████████████` 100% |
| Wire protocols & sync: IMAP, POP3, SMTP, TLS, OAuth2 | 11 | 0 | 0 | `████████████████████` 100% |
| Compose & search: editor, drafts/outbox, threading, filters, tags | 6 | 1 | 1 | `██████████████████░░` 88% |
| Address book & calendar: local contacts, .ics, recurrence | 7 | 0 | 2 | `████████████████░░░░` 78% |
| Interfaces: GPUI GUI, threads, CLI, TUI, HTML mail | 5 | 0 | 2 | `██████████████░░░░░░` 71% |
| Security & platform: passwords, encryption, add-ons | 2 | 0 | 4 | `███████░░░░░░░░░░░░░` 33% |
| **All** | **40** | **1** | **10** | `████████████████░░░░` 80% |

"Done" is implemented (matches + with-gaps) over all items in the area; One partial item remains: message filters (CLI, GUI editor, applied at sync) support a subset of Thunderbird's conditions and actions — no copy/forward/reply/priority actions or date/status conditions yet (see [docs/PARITY.md](docs/PARITY.md)).

</details>
<!-- coverage:end -->

Left out on purpose or not yet ported: the Gecko/XUL runtime (replaced by GPUI), CardDAV/LDAP, tasks/alarms, OpenPGP/S-MIME, add-ons, chat/RSS/NNTP, EWS/MAPI/mobile sync, Fluent localisation, Thunderbird themes, and saved searches/virtual folders — every row is in [docs/PARITY.md](docs/PARITY.md), nothing is stubbed silently.

## Build & test
```sh
cargo build --release        # binaries: target/release/bya (+ bya-gui)
cargo test --workspace       # unit + mock-server + CLI e2e tests
```

Requires a stable Rust toolchain. Dependencies: `serde`, `serde_json`,
`native-tls`, `crossterm`, `gpui-kit`, `rfd`.

## GUI

```sh
cargo run -p bya-gui --release            # or ./target/release/bya-gui
bya-gui --profile DIR                     # same profile as the CLI
```
On macOS, `gpui-kit` brings the platform backend (including `font-kit`
text rendering), so building does not require the Metal compiler
(`metal`/`metallib` from a full Xcode install).

For a bundled macOS app (Dock/Finder icon from
`crates/bya-gui/assets/icon.icns`, ad-hoc signed):

```sh
./scripts/build-app.sh   # -> target/release/Bya Mail.app
open target/release/Bya Mail.app
```

Signed and notarized macOS release builds come from
`scripts/release.sh`; Linux and Windows builds from the GitHub Actions
release workflow. See [docs/RELEASING.md](docs/RELEASING.md).

Building on Linux needs the GPUI and keyring system libraries, e.g. on
Debian/Ubuntu: `pkg-config clang libxkbcommon-x11-dev libwayland-dev
libx11-xcb-dev libfontconfig-dev libvulkan-dev libssl-dev
libdbus-1-dev` (the full list is in `.github/workflows/release.yml`).

The app icon is original artwork defined in
[`packaging/brand/bya-mail.svg`](packaging/brand/bya-mail.svg) (rendered
master: `packaging/brand/bya-mail-1024.png`). Regenerate the platform icon
assets with `packaging/macos/generate-icons.py`.

Thunderbird-style three-pane mail window (GPUI; HTML mail uses a native WKWebView on macOS).

The GUI is built with [GPUI Kit](https://github.com/longbridge/gpui-kit)
(`gpui-kit` 1.x: GPUI + styled components + Lucide icons, one dependency):
kit `Button`/`Avatar`/`Switch`/icons throughout. Appearance (Settings →
Appearance) is System (follows OS light/dark live) or forced Light/Dark,
persisted in `settings.json`; Light uses soft daylight tones, Dark uses night tones.

- Navigation rail (Mail / Calendar, Contacts, Accounts, Settings;
  Cmd+1 / Cmd+2 switch sections, last section is remembered).
- Mail toolbar (folder search, Get Messages); New message in the folder
  pane; Reply/Reply All/Forward/Flag/Archive/Junk/Delete in the reading pane.
- Left folder pane with unread-count badges; centre message list with
  sender avatars (unread bold + dot, flag marker, attachment `@`);
  right reading pane (selectable — drag to select, Cmd+C copies; URLs
  highlighted): the `text/html` part rendered as a full styled page in an
  embedded, offline WKWebView on macOS (sanitized, CSS preserved,
  remote images blocked until requested and only served from the app's
  cache, `cid:` images inlined; GPUI fallback elsewhere) and plain text
  unchanged for plain-only mail, with a "View as plain text" toggle;
  full headers, attachment cards (Save…), and collapsible HTML source.
- Compose dialog: From picker, To/Cc/Bcc, attachments via file picker,
  Send / Save Draft / Send Later, Ctrl+Enter (or Cmd+Enter) to send.
- Account Settings dialog (add/remove accounts, same env-var password
  rule), Address Book dialog (search/add/import/export vCard).
- Calendar view (full window): Day / Week / Month layouts with
  colour-coded events from every visible calendar, an all-day lane,
  overlapping events side by side, and a now-line; sidebar with a mini
  month, calendar list (show/hide, per-calendar `.ics` import/export, new
  calendar). Click an hour slot (or double-click a month cell) to create
  an event, click an event to edit/move/delete it (all-day,
  Daily/Weekly/Monthly/Yearly recurrence). Keys: T today, ←/→ navigate,
  D/W/M view, N new event.
  Get Messages also syncs Google Calendar into local calendars
  (read-only CalDAV mirror) for signed-in accounts; CLI equivalent is
  `bya sync --calendar`. Sign-ins granted before the calendar
  OAuth scope was added must sign in again once.
- Sync and SMTP send run on background threads; the status bar shows
  progress and results. All state lives in the same profile/Maildir
  as the CLI — the two front-ends are interchangeable.
- Background sync (Settings → General → Background sync): every
  account is checked on a timer (Off/5/10/15/30/60 min — Thunderbird's
  biff interval); accounts with a live IMAP IDLE session are synced
  by push and only fall back to a slow safety sweep, while non-IDLE
  servers keep the normal timer. New mail raises a macOS notification
  (fixed identifier, so it replaces rather than stacks). IDLE push and
  the startup sync notify too; the manual Get Messages button stays quiet.

## Quick start

```sh
export BYA_HOME=~/.bya          # or pass --profile DIR anywhere
export MYMAIL_PW='…'                       # password lives in env, never on disk

bya import-thunderbird          # bring Thunderbird accounts + local mail
bya init
bya account add --email you@example.com --name "You"
  --imap mail.example.com:993 --imap-user you --imap-security tls
  --smtp mail.example.com:465  --smtp-user you  --smtp-security tls
  --password-env MYMAIL_PW

bya sync --imap                     # download new mail (incremental)
bya mail list                       # Inbox
bya mail search from:alice is:unread
bya mail read <id-prefix>
bya compose --to bob@example.com --subject "Hi" --body "Hello"   # sends via SMTP
bya compose --to bob@example.com --subject "Later" --body-file draft.txt --draft
bya tui                             # three-pane terminal UI
```

## Commands

| Area | Commands |
|---|---|
| Profile | `init` |
| Accounts | `account add`, `account list` |
| Folders | `folder list\|create\|delete` |
| Mail | `mail list\|read\|search\|flags\|tag\|untag\|delete\|move\|junk\|not-junk`, `compose`, `import-mbox`, `export-mbox`, `import-thunderbird` |
| Tags | `tag list\|add\|rename\|color\|delete` (Thunderbird-compatible; synced as IMAP keywords) |
| Network | `sync [--imap\|--pop3] [--delete-from-server] [--calendar]` |
| Address book | `addressbook list\|search\|add\|import\|export` (vCard) |
| UI | `tui` |

Every command accepts `--json` for machine-readable output (list/search/
account/addressbook). Mail ids may be given as any unique prefix/substring
of the printed Maildir key.

Search syntax (whitespace = AND): bare words match subject/from/to/body;
`from:`, `to:`, `subject:`, `before:YYYY-MM-DD`, `after:YYYY-MM-DD`,
`has:attachment`, `is:unread|read|flagged|deleted`, `tag:NAME` (`tag:"to do"`); `"quoted phrases"` work.

## Profile layout

```
$BYA_HOME/
  accounts.json      accounts + server settings (password = env-var/keychain *name* only)
  addressbook.json   local contacts
  templates.json     compose templates (CLI `template` commands)
  spam.json          junk-filter training counts (tokens)
  junk-senders.json  explicit blocked sender addresses (Mark as Junk)
  vip-senders.json   VIP correspondents: sender email + highlight color (never auto-junked)
  tags.json          tag definitions: name, color, IMAP keyword (default: Thunderbird's five)
  gloda.sqlite3      full-text search index (rebuilt/reconciled on search)
  thunderbird-import.json          resumable Thunderbird local-mail import marker
  Calendars/<id>.ics   local calendars (iCalendar, one file per calendar)
  sync/<acct>-imap.json, <acct>-pop3.json, <acct>-condstore.json   server UID/UIDL/modseq maps
  Mail/
    message-tags.json   tag keywords per message key (follow moves)
    Inbox/{cur,new,tmp}
    .Sent/{cur,new,tmp}   .Drafts/  .Trash/  .Archive/  .Junk/  .Outbox/
    .A.B.C/{cur,new,tmp}   nested folder A/B/C (Maildir++ '.' separator)
```

Mail is stored as a standard [Maildir](https://en.wikipedia.org/wiki/Maildir):
flags live in filenames (`:2,SF`), so other Maildir tools (Dovecot, mutt)
can read the same store. mbox import/export is supported for migration
from Thunderbird's default mbox folders.

## Security notes

- Passwords are **never written to the profile**: accounts reference
  them by environment-variable name (`--password-env VAR`, checked
  first) or by OS keychain item name (`--password-keychain ACCT`
  in the CLI, keychain fields in GUI Account Settings; service
  `bya`): the macOS Keychain via the `security` tool, the Secret
  Service (GNOME Keyring / KWallet) on Linux, Credential Manager on
  Windows.
- Implicit TLS (ports 993/995/465) via `native-tls`; STARTTLS
  (`starttls` security) upgrades the plain connection after the
  greeting via `rustls` (IMAP CAPABILITY / POP3 STLS / SMTP EHLO
  checks; refuses to downgrade when not advertised).
- No message encryption/signing (OpenPGP/S-MIME) yet — see PARITY.md.
- **OAuth2 (Gmail/Google Workspace):** Bya Mail ships **no** OAuth client.
  Register your own Google Cloud OAuth client (type **Desktop app**:
  console.cloud.google.com → APIs & Services → Credentials → Create OAuth
  client ID) and supply its ID/secret via the environment: exported vars,
  or a `<profile>/.env` file (mode 0600; template: `.env.example` at the
  repo root). Only `<profile>/.env` is read. Flow is loopback + PKCE with
  a CSRF `state` check.

  Fastest path — one-click Gmail sign-in once `GOOGLE_OAUTH_CLIENT_ID` and
  `GOOGLE_OAUTH_SECRET` are set (env or `<profile>/.env`): in the GUI press
  **Add Gmail (one click)** in Account Settings (or CLI:
  `bya account gmail`). Browser sign-in only; the account is created
  from the signed-in email (ID token) with Gmail hosts and
  `[Gmail]/All Mail` excluded:

  ```sh
  bya account gmail        # or the GUI one-click button
  bya sync --imap          # XOAUTH2 from now on
  ```

  Manual equivalent:

  ```sh
  bya account add --email you@gmail.com --name You \
    --imap imap.gmail.com:993 --imap-user you@gmail.com --imap-security tls \
    --smtp smtp.gmail.com:465 --smtp-user you@gmail.com --smtp-security tls \
    --oauth-client-id "$GOOGLE_OAUTH_CLIENT_ID" \
    --oauth-client-secret-env GOOGLE_OAUTH_SECRET \
    --exclude-folder '[Gmail]/All Mail'
  bya account oauth                 # browser sign-in (loopback + PKCE)
  ```

  Or pass your own client explicitly (`--oauth-client-id … --oauth-client-secret-env VAR`,
  secret read from the named env var / `.env`, never stored in the profile).
  Profiles created with older Bya Mail builds used a built-in client that no
  longer ships: re-run sign-in (`bya account oauth` / GUI "Sign in with
  Google") with your own client to replace the stored refresh token.

  Refresh/access tokens live in `<profile>/oauth.json` (mode 0600).
  `--exclude-folder` (repeatable, `*` = prefix) skips remote folders at
  sync time — recommended for `[Gmail]/All Mail`, which would otherwise
  duplicate every message. The GUI also provides the manual fields and
  a "Sign in with Google" button in Account Settings (blank OAuth fields =
  `GOOGLE_OAUTH_CLIENT_ID`/`GOOGLE_OAUTH_SECRET` from env or `<profile>/.env`).

- **OAuth2 (Microsoft 365 / Outlook.com / Hotmail):** Microsoft has turned
  off password login for these accounts; sign in with Microsoft instead.
  In the GUI press **Add Microsoft 365 / Outlook (one click)** in Account
  Settings, or:

  ```sh
  bya account outlook      # browser sign-in, account auto-created
  bya sync --imap
  ```

  The account uses `outlook.office365.com` (IMAP 993 / POP3 995) and
  `smtp.office365.com:587` (STARTTLS) with XOAUTH2. Mail only: Microsoft
  365 has no CalDAV, so calendars are not synced for these accounts.

  The Microsoft client is a *public* client (no secret). Release builds
  bake its ID in via `BYA_MICROSOFT_CLIENT_ID=<id> cargo build …`;
  otherwise set `MICROSOFT_OAUTH_CLIENT_ID` (env or `<profile>/.env`). To
  register one: Microsoft Entra admin center → App registrations → New
  registration; supported account types "Accounts in any organizational
  directory and personal Microsoft accounts"; platform **Mobile and desktop
  applications** with redirect URI `http://localhost`; enable "Allow
  public client flows"; API permissions (Office 365 Exchange Online, or
  search "outlook.office.com"): `IMAP.AccessAsUser.All`,
  `POP.AccessAsUser.All`, `SMTP.Send`, plus `offline_access`, `openid`,
  `email`. Work/school tenants may require admin consent unless the app's
  publisher is verified, and tenant admins can disable IMAP/POP/SMTP AUTH
  per mailbox.


## Thunderbird import

On first run Bya Mail detects the default Thunderbird profile
(`~/Library/Thunderbird/profiles.ini` on macOS, `~/.thunderbird` on Linux):
it imports the account settings (IMAP/POP3/SMTP servers and identities,
passwords never copied) and streams every local mbox folder from
`ImapMail/` and `Mail/` into its own Maildir in the background. The import is
resumable and skips files already imported (`<profile>/thunderbird-import.json`).

Manual / CLI forms:

```sh
bya import-thunderbird                      # accounts + local mailboxes
bya import-thunderbird --accounts-only      # accounts only
bya import-thunderbird-mail --source DIR    # local mailboxes only
bya import-thunderbird --source /path/to/profile --force
```

Passwords: password accounts get a Keychain item name (the account email,
service `bya`) and OAuth2 accounts get an OAuth provider config; enter
passwords or sign in from Account Settings (GUI) or `bya account oauth`.
Note: in this first version Bya Mail stores folders globally, so local mail
from multiple accounts that share a folder name (Inbox, Sent, …) is merged
into that folder; all messages remain searchable and readable.

The `MCP server` from upstream was removed from Bya Mail (no loopback HTTP
agent port).

## Crates

| Crate | Role |
|---|---|
| `bya-core` | domain model: accounts, folders, flags, search queries, address book, dates |
| `bya-mime` | RFC 5322/MIME parse+build, RFC 2047, base64/QP, HTML→text |
| `bya-store` | Maildir storage, mbox import/export, incremental-sync UID maps |
| `bya-proto` | IMAP4rev1 / POP3 / SMTP clients over any `Read+Write` stream |
| `bya-calendar` | iCalendar (RFC 5545) parse/build, RRULE expansion, `.ics` calendar storage |
| `bya-app` | use-case layer shared by every frontend: account sync (per-account lock), SMTP send / draft / outbox, Gmail provisioning |
| `bya-cli` | the `bya` binary: CLI + crossterm TUI |
| `bya-gui` | the `bya-gui` binary: desktop GUI (mail and calendar views, compose/event/account/address-book dialogs) |

## License

MPL-2.0 — see [LICENSE](LICENSE); every Rust source file carries the MPL Exhibit A notice. Mail-engine behaviour modelled on Mozilla Thunderbird's `mailnews/` subsystems (also MPL-2.0) is credited in each file's header and listed in [NOTICE](NOTICE).

Bya Mail is not affiliated with or endorsed by Mozilla; "Thunderbird" is a trademark of the Mozilla Foundation.
