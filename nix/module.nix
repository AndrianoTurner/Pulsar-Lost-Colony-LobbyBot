self:
{ config, lib, pkgs, ... }:
let
  cfg = config.services.pulsar-lobby-bot;
in {
  options.services.pulsar-lobby-bot = {
    enable = lib.mkEnableOption "the PULSAR Discord lobby bot";
    tokenFile = lib.mkOption {
      type = lib.types.addCheck lib.types.externalPath
        (path: !lib.hasPrefix "${builtins.storeDir}/" (toString (/. + path)));
      description = "Absolute path to the Discord bot token file outside the Nix store.";
    };
    channelIds = lib.mkOption {
      type = lib.types.nonEmptyListOf (lib.types.addCheck lib.types.str
        (id: builtins.match "[0-9]+" id != null));
      description = "Non-empty list of numeric Discord channel IDs where the status message is published.";
    };
    gameVersion = lib.mkOption {
      type = lib.types.nonEmptyStr;
      default = "v1.2.10_1.104";
      description = "Full Photon app version, including the PUN suffix.";
    };
    proxy = lib.mkOption {
      type = lib.types.nullOr (lib.types.addCheck lib.types.nonEmptyStr
        (proxy: !lib.hasInfix "@" proxy));
      default = null;
      description = "Optional credential-free HTTP CONNECT proxy URL for Photon (must not contain `@` or embedded credentials because the unit environment is world-readable); null connects directly.";
    };
    listenAddress = lib.mkOption {
      type = lib.types.nullOr lib.types.nonEmptyStr;
      default = null;
      description = "Optional address for the unauthenticated public rooms JSON API. When null (the default), the HTTP server is disabled and does not bind a port; setting `0.0.0.0:<port>` exposes the API without authentication, so restrict access with a firewall or reverse proxy.";
    };
  };

  config = lib.mkIf cfg.enable {
    systemd.services.pulsar-lobby-bot = {
      description = "PULSAR Discord lobby bot";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      environment = {
        CHANNEL_IDS = lib.concatStringsSep "," cfg.channelIds;
        GAME_VERSION = cfg.gameVersion;
      } // lib.optionalAttrs (cfg.listenAddress != null) {
        LISTEN_ADDRESS = cfg.listenAddress;
      } // lib.optionalAttrs (cfg.proxy != null) {
        PHOTON_PROXY = cfg.proxy;
      };
      serviceConfig = {
        ExecStart = lib.getExe self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        LoadCredential = [ "token:${cfg.tokenFile}" ];
        DynamicUser = true;
        Restart = "on-failure";
        RestartSec = 10;
      };
    };
  };
}
