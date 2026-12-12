# freminal-bot

The Discord bot for [Freminal](https://github.com/fredsystems/freminal). It
keeps the server's project channels in step with GitHub and gives
contributors roles for what they have done.

- **Issues and pull requests**: one forum post per item, tagged with its
  state (`Open`, `Draft`, `Merged`, `Closed`, `Not planned`). The post's
  first message is edited as the item changes. State changes, comments and
  reviews are posted as replies. Closed items are archived and locked, so the
  forum's active list is the open work, and members can reply in open posts
  only. Issues opened by bots (Renovate's dependency dashboard) are skipped.
- **Releases and nightly builds**: one message per release in its channel,
  with download links. The newest release on each track is pinned.
- **Contributor roles**: members link their GitHub account with `/link`
  (verified through GitHub's device flow). The bot grants roles as they
  reach each threshold and sends them a DM, plus an optional public
  shoutout.
- **Server layout**: the categories and channels the bot manages, with their
  complete permissions, are declared in [`layout.toml`](layout.toml). The bot
  creates missing ones at startup and reports drift; `/layout apply` fixes it.
- **Welcome and help**: a welcome message for new members, and a pinned,
  self-updating command list in the commands channel.
- **Status board**: a live status message alone in `#bot-status` (Discord
  connection, last reconcile, last webhook, errors), and a line per notable
  event in `#bot-log`. `/healthz` fails once Discord has been unreachable for 5 minutes, so
  an external probe catches a dead bot.

## Roles

| Role         | Default threshold                                   |
| ------------ | --------------------------------------------------- |
| Bug Reporter | 1 issue opened and not closed as "not planned"      |
| Bug Hunter   | 3 issues closed as completed                        |
| Contributor  | 1 merged pull request                               |
| Core         | 10 merged pull requests                             |

Counts cover the followed repository only. A role is enabled by setting its
role ID, and every threshold can be changed. The bot only removes roles it
granted itself, so a role given by hand (Core for a maintainer, say) is
never taken away. Counts are refreshed shortly after a relevant issue or
pull request event, and for everyone once a day.

## Commands

| Command         | Who      | What it does                                      |
| --------------- | -------- | ------------------------------------------------- |
| `/help`         | everyone | List the commands                                 |
| `/link`         | everyone | Link a GitHub account (device-flow code and URL)  |
| `/unlink`       | everyone | Remove the link and the roles it earned           |
| `/whoami`       | everyone | Show the linked account and progress to each role |
| `/shoutouts`    | everyone | Turn public role announcements on or off          |
| `/resync`       | admins   | Re-sync posts and releases, and recount everyone  |
| `/layout check` | admins   | Show where the server differs from the layout     |
| `/layout apply` | admins   | Create missing channels and reset permissions     |

Command replies are only visible to the person who ran them. Admin commands
are shown by Discord only to members with Manage Server, and the bot also
requires the role set by `DISCORD_ROLE_ADMIN_ID` (or server ownership).

## Server layout

[`layout.toml`](layout.toml) is built into the bot; `LAYOUT_FILE` replaces
it. Each channel lists its complete permission overwrites. Roles are
referenced as `@everyone`, `@bot`, a configured role key (`contributor`,
`admin`, ...) or a role name. Channels are matched by name in their category,
then by `renamed_from`, then by name anywhere, so renaming one in the file
renames it on the server instead of creating a duplicate.

At startup the bot creates whatever is missing and only reports drift, so a
change made by hand is never silently reverted. `/layout apply` resets every
listed channel to the file. `freminal-bot --check-layout` prints the report
and `--apply-layout` applies it, then exit; both use only the REST API, so
they are safe next to a running instance.

Discord rejects any change to a permission the bot's role does not hold, so
bits the bot lacks are left as they are on the server and ignored by drift
checks; the report lists permissions the layout needs that the role is
missing. Inside a category, the bot also needs every permission it sets on
that category's channels, and Manage Channels and Manage Permissions to edit
the category at all. If a category's overwrites deny those to the bot, give
the bot's role an allow for them by hand once.

What a layout change can do, all tested against a live server: create
categories and channels, change any channel's permissions and topic, rename a
channel (`renamed_from`), and move it to another category. What it does not
do: delete anything (an entry removed from the file is simply no longer
managed), or change a channel's type (a text channel listed as a forum makes
a new forum next to it). Permissions the bot cannot set, either because its
role lacks them or because Discord lets only a person grant Manage
Permissions, are named per channel in the report, and the rest is still
applied.

To change the layout: edit `layout.toml`, run
`LAYOUT_FILE=layout.toml freminal-bot --check-layout` to see exactly what
will happen, release and deploy, then run `/layout apply`.

## How it works

GitHub delivers webhooks to `POST /github/webhook`. The handler checks the
`X-Hub-Signature-256` signature, drops redeliveries it has already seen,
and queues the event. A single worker drains the queue, so two events for
the same issue cannot race. On startup and every six hours the bot
reconciles with the GitHub API: it posts any open item it does not know
about, updates posts for items that changed while it was down, reopens open
posts that Discord archived for inactivity, and announces the newest release
on each track. Closed history is not backfilled.

State lives in one SQLite file: the post for each item, the message for each
release, account links, role grants, cached counts, and the pinned help and
status messages.

## Setup

### 1. Discord application

1. Create an application at <https://discord.com/developers/applications>
   and add a bot. Copy the bot token.
2. Under **Bot**, enable the **Server Members Intent**. The bot uses it to
   forget links when members leave.
3. Invite it with the OAuth2 URL generator, scopes `bot` and
   `applications.commands`, and these permissions: View Channels, Manage
   Channels, Manage Roles, Send Messages, Send Messages in Threads, Create
   Public Threads, Create Private Threads, Manage Threads, Manage Messages,
   Embed Links, Read Message History, Add Reactions, Use Application Commands
   and Pin Messages. The layout can only grant permissions the bot has.
4. In **Server Settings → Roles**, drag the bot's role **above** every role
   it should grant. Discord refuses role changes otherwise.

### 2. Discord channels and roles

- The layout creates the channels it lists, but the forums' **tags** must be
  added by hand: `Open`, `Closed`, `Not planned` on the issues forum and
  `Open`, `Draft`, `Merged`, `Closed` on the pull requests forum. They are
  matched by name, ignoring case; a missing tag is logged at startup.
- Create the roles you want: Bug Reporter, Bug Hunter, Contributor, Core, and
  an Admin role with Manage Server (so Discord shows it the admin commands).
- Point Discord's own join messages at the welcome channel: Server Settings →
  Overview → System Messages Channel.

With Developer Mode on (User Settings → Advanced), right-click a channel or
role to copy its ID.

### 3. GitHub App

Create an App under the organisation's **Settings → Developer settings →
GitHub Apps**:

- **Webhook URL**: `https://bot.freminal.com/github/webhook`
- **Webhook secret**: a long random string (`openssl rand -hex 32`)
- **Enable Device Flow**: on (needed by `/link`)
- **Repository permissions**: Contents, Issues, Pull requests and Metadata,
  all read-only
- **Subscribe to events**: Issues, Issue comment, Pull request, Pull request
  review, Release

Then generate a private key, note the **App ID** and **Client ID**, and
install the App on the repository.

### 4. Configuration

Everything is read from the environment (each setting also has a matching
`--flag`; see `freminal-bot --help`). Secrets are only read from the
environment, never from flags. Each one can instead be given as `NAME_FILE`,
the path of a file containing it. Leave an unused optional setting unset: an
empty value is rejected rather than treated as unset.

| Variable                       | Required | Notes                                  |
| ------------------------------ | -------- | -------------------------------------- |
| `DISCORD_TOKEN`                | yes      | secret                                 |
| `GITHUB_APP_PRIVATE_KEY`       | yes      | secret, PEM                            |
| `GITHUB_WEBHOOK_SECRET`        | yes      | secret                                 |
| `GITHUB_APP_ID`                | yes      |                                        |
| `GITHUB_CLIENT_ID`             | yes      | the App's client ID                    |
| `GITHUB_REPO`                  | no       | default `fredsystems/freminal`         |
| `DISCORD_GUILD_ID`             | yes      |                                        |
| `DISCORD_ISSUES_FORUM_ID`      | yes      | forum channel                          |
| `DISCORD_PULLS_FORUM_ID`       | yes      | forum channel                          |
| `DISCORD_RELEASES_CHANNEL_ID`  | yes      | text channel                           |
| `DISCORD_NIGHTLY_CHANNEL_ID`   | yes      | text channel                           |
| `DISCORD_SHOUTOUTS_CHANNEL_ID` | no       | public role announcements              |
| `DISCORD_ROLE_BUG_REPORTER_ID` | no       | unset disables the role                |
| `DISCORD_ROLE_BUG_HUNTER_ID`   | no       | unset disables the role                |
| `DISCORD_ROLE_CONTRIBUTOR_ID`  | no       | unset disables the role                |
| `DISCORD_ROLE_CORE_ID`         | no       | unset disables the role                |
| `DISCORD_ROLE_ADMIN_ID`        | no       | may use admin commands                 |
| `LAYOUT_FILE`                  | no       | replaces the built-in `layout.toml`    |
| `THRESHOLD_BUG_REPORTER`       | no       | default 1; 0 disables                  |
| `THRESHOLD_BUG_HUNTER`         | no       | default 3; 0 disables                  |
| `THRESHOLD_CONTRIBUTOR`        | no       | default 1; 0 disables                  |
| `THRESHOLD_CORE`               | no       | default 10; 0 disables                 |
| `NIGHTLY_TAG_PREFIX`           | no       | default `nightly-`; prereleases count  |
| `LISTEN_ADDR`                  | no       | default `127.0.0.1:8787`               |
| `DATABASE_PATH`                | no       | default `freminal-bot.sqlite`          |
| `RUST_LOG`                     | no       | default `info`                         |

## Development

```bash
direnv allow        # or: nix develop
cp .env.example .env
$EDITOR .env        # loaded by direnv
cargo run
```

Use a separate test server, a separate Discord application and a separate
GitHub App, so a development run never touches the real channels. Slash
commands and reconciliation work without inbound webhooks. To receive
webhooks locally, point the development App's webhook URL at a
[smee.io](https://smee.io) channel and forward it:

```bash
nix run nixpkgs#smee-client -- -u https://smee.io/<channel> -t http://127.0.0.1:8787/github/webhook
```

Checks, the same as CI:

```bash
pre-commit run --all-files
cargo test
cargo machete
nix build .#freminal-bot
```

## Deployment

The flake exports `packages.<system>.freminal-bot` and a NixOS module:

```nix
{
  imports = [ inputs.freminal-bot.nixosModules.default ];

  services.freminal-bot = {
    enable = true;
    # KEY=value lines (IDs and, if you like, the secrets too), e.g. a sops template.
    environmentFile = config.sops.templates."freminal-bot.env".path;
    # Or individual secret files, passed in as systemd credentials:
    # discordTokenFile = config.sops.secrets."freminal-bot/discord-token".path;
  };
}
```

The service runs as a dynamic user with its database in
`/var/lib/freminal-bot` and listens on `127.0.0.1:8787`. Put a TLS reverse
proxy in front for `bot.freminal.com`, forwarding `/github/webhook`.
`/healthz` returns `ok`, or 503 once the Discord connection has been down for
5 minutes.

## License

[MIT](LICENSE)
