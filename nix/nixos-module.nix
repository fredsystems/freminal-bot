{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.freminal-bot;
  inherit (lib)
    mkEnableOption
    mkIf
    mkOption
    types
    ;

  # Secret name -> credential name. Each configured file is handed over with
  # LoadCredential and announced to the bot as `<NAME>_FILE`.
  secretFiles = lib.filterAttrs (_: path: path != null) {
    DISCORD_TOKEN = cfg.discordTokenFile;
    GITHUB_APP_PRIVATE_KEY = cfg.githubAppPrivateKeyFile;
    GITHUB_WEBHOOK_SECRET = cfg.githubWebhookSecretFile;
  };
  credentialName = lib.toLower;
in
{
  options.services.freminal-bot = {
    enable = mkEnableOption "the Freminal Discord bot";

    package = mkOption {
      type = types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.freminal-bot;
      defaultText = lib.literalExpression "freminal-bot.packages.\${system}.freminal-bot";
      description = "The freminal-bot package to run.";
    };

    listenAddress = mkOption {
      type = types.str;
      default = "127.0.0.1:8787";
      description = ''
        Address of the GitHub webhook endpoint (`/github/webhook`) and the
        health check (`/healthz`). Keep it on loopback and put a TLS reverse
        proxy in front of it.
      '';
    };

    settings = mkOption {
      type = types.attrsOf types.str;
      default = { };
      example = {
        GITHUB_APP_ID = "123456";
        DISCORD_GUILD_ID = "1100000000000000000";
      };
      description = ''
        Non-secret environment variables, as documented in the README
        (`GITHUB_APP_ID`, `DISCORD_*_ID`, `THRESHOLD_*`, ...). Anything here
        lands in the Nix store; use `environmentFile` for values that should
        not.
      '';
    };

    environmentFile = mkOption {
      type = types.nullOr types.path;
      default = null;
      example = "/run/secrets/freminal-bot.env";
      description = ''
        A file of `KEY=value` lines loaded into the environment, for settings
        kept out of the Nix store (a sops template, for example). It may
        carry the secrets too, as `DISCORD_TOKEN=...` and so on, instead of
        the `*File` options.
      '';
    };

    discordTokenFile = mkOption {
      type = types.nullOr types.path;
      default = null;
      description = "File holding the Discord bot token.";
    };

    githubAppPrivateKeyFile = mkOption {
      type = types.nullOr types.path;
      default = null;
      description = "File holding the GitHub App's PEM private key.";
    };

    githubWebhookSecretFile = mkOption {
      type = types.nullOr types.path;
      default = null;
      description = "File holding the GitHub App's webhook secret.";
    };

    logLevel = mkOption {
      type = types.str;
      default = "freminal_bot=info,warn";
      description = "`RUST_LOG` filter.";
    };
  };

  config = mkIf cfg.enable {
    systemd.services.freminal-bot = {
      description = "Freminal Discord bot";
      wantedBy = [ "multi-user.target" ];
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];

      environment =
        cfg.settings
        // {
          LISTEN_ADDR = cfg.listenAddress;
          DATABASE_PATH = "/var/lib/freminal-bot/freminal-bot.sqlite";
          RUST_LOG = cfg.logLevel;
        }
        // lib.mapAttrs' (
          name: _: lib.nameValuePair "${name}_FILE" "%d/${credentialName name}"
        ) secretFiles;

      serviceConfig = {
        ExecStart = lib.getExe cfg.package;
        Restart = "on-failure";
        RestartSec = "30s";

        DynamicUser = true;
        StateDirectory = "freminal-bot";
        EnvironmentFile = lib.optional (cfg.environmentFile != null) cfg.environmentFile;
        # LoadCredential rather than a bind mount, so it works with
        # DynamicUser, which has no stable uid to chown the files to.
        LoadCredential = lib.mapAttrsToList (name: path: "${credentialName name}:${path}") secretFiles;

        # Hardening. The bot makes outbound HTTPS calls, listens on one TCP
        # port, and writes only its own state directory.
        AmbientCapabilities = [ ];
        CapabilityBoundingSet = [ ];
        DevicePolicy = "closed";
        LockPersonality = true;
        MemoryDenyWriteExecute = true;
        NoNewPrivileges = true;
        PrivateDevices = true;
        PrivateTmp = true;
        ProtectClock = true;
        ProtectControlGroups = true;
        ProtectHome = true;
        ProtectHostname = true;
        ProtectKernelLogs = true;
        ProtectKernelModules = true;
        ProtectKernelTunables = true;
        ProtectProc = "invisible";
        ProtectSystem = "strict";
        RemoveIPC = true;
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];
        RestrictNamespaces = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        SystemCallArchitectures = "native";
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
          "~@resources"
        ];
        UMask = "0077";
      };
    };
  };
}
