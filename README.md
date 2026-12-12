# freminal-bot

The Discord bot for [Freminal](https://github.com/fredsystems/freminal). It
keeps the server's project channels in step with GitHub and gives
contributors roles for what they have done.

- **Issues and pull requests**: one forum post per item, tagged with its
  state (`Open`, `Draft`, `Merged`, `Closed`, `Not planned`). The post's
  first message is edited as the item changes. State changes, comments and
  reviews are posted as replies. Closed items are archived, so the forum's
  active list is the open work, and the tags filter it.
- **Releases and nightly builds**: one message per release in its channel,
  with download links. The newest release on each track is pinned.
- **Contributor roles**: members link their GitHub account with `/link`
  (verified through GitHub's device flow). The bot grants roles as they
  reach each threshold and sends them a DM, plus an optional public
  shoutout.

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

| Command      | Who           | What it does                                      |
| ------------ | ------------- | ------------------------------------------------- |
| `/link`      | everyone      | Link a GitHub account (device-flow code and URL)  |
| `/unlink`    | everyone      | Remove the link and the roles it earned           |
| `/whoami`    | everyone      | Show the linked account and progress to each role |
| `/shoutouts` | everyone      | Turn public role announcements on or off          |
| `/resync`    | Manage Server | Re-sync posts and releases, and recount everyone  |

Command replies are only visible to the person who ran them.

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
release, account links, role grants and cached counts.

## Setup

### 1. Discord application

1. Create an application at <https://discord.com/developers/applications>
   and add a bot. Copy the bot token.
2. Under **Bot**, enable the **Server Members Intent**. The bot uses it to
   forget links when members leave.
3. Invite it with the OAuth2 URL generator, scopes `bot` and
   `applications.commands`, and these permissions: View Channels, Send
   Messages, Send Messages in Threads, Create Public Threads, Manage
   Threads, Embed Links, Read Message History, Pin Messages (or Manage
   Messages) and Manage Roles.
4. In **Server Settings → Roles**, drag the bot's role **above** every role
   it should grant. Discord refuses role changes otherwise.

### 2. Discord channels and roles

- Create two **forum** channels, one for issues and one for pull requests.
- Add tags to the issues forum: `Open`, `Closed`, `Not planned`.
- Add tags to the pull requests forum: `Open`, `Draft`, `Merged`, `Closed`.
- Two text channels for releases and nightly builds, and optionally one for
  shoutouts.
- The roles you want: Bug Reporter, Bug Hunter, Contributor, Core.

Tags are matched by name, ignoring case. A missing tag is logged at startup
and posts are created without it. With Developer Mode on (User Settings →
Advanced), right-click a channel or role to copy its ID.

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
`/healthz` returns `ok` for monitoring.

## License

[MIT](LICENSE)
