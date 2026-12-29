# The base of a server, per ADR-1800: SSH with keys only, the nftables firewall, and Nix with flakes and a
# weekly garbage collection. A deploy tool reaches the server as root with a key.
{
  config,
  lib,
  options,
  ...
}:
let
  inherit (lib) mkOption types;

  cfg = config.tabkit.server;
  # The egress module of ADR-1300 at a level that reaches no internet, when the machine imports it.
  closedEgress =
    options ? tabkit.egress
    && config.tabkit.egress.enable
    && lib.elem config.tabkit.egress.level [
      "internal"
      "airgap"
    ];
in
{
  options.tabkit.server = {
    enable = mkOption {
      type = types.bool;
      default = false;
      description = "Whether the machine takes the server base of this module.";
    };
    adminKeys = mkOption {
      type = types.nonEmptyListOf types.str;
      description = "The SSH public keys that log in as root. No password logs in.";
    };
    keepGenerations = mkOption {
      type = types.str;
      default = "30d";
      description = "How long the garbage collection keeps an old system generation, so a rollback can reach it.";
    };
    diskHealth = {
      enable = mkOption {
        type = types.bool;
        default = false;
        description = "Whether smartd watches each disk and an exporter publishes the SMART and RAID state.";
      };
      exporterAddress = mkOption {
        type = types.str;
        default = "127.0.0.1";
        description = "The address of the SMART exporter.";
      };
    };
  };

  config = lib.mkIf cfg.enable {
    time.timeZone = lib.mkDefault "UTC";

    services.openssh = {
      enable = true;
      openFirewall = true;
      settings = {
        PasswordAuthentication = false;
        KbdInteractiveAuthentication = false;
        PermitRootLogin = "prohibit-password";
      };
    };
    users.users.root.openssh.authorizedKeys.keys = cfg.adminKeys;
    users.mutableUsers = false;

    networking.nftables.enable = true;
    networking.firewall.enable = true;

    nix.settings = {
      experimental-features = [
        "nix-command"
        "flakes"
      ];
      trusted-users = [ "root" ];
      # The global flake registry lives on channels.nixos.org, so a closed site reads none. A ref such as
      # `nixpkgs#hello` would fetch it and retry for a minute. The registry of the machine still resolves such a ref.
      flake-registry = lib.mkIf closedEgress "";
    };
    nix.gc = {
      automatic = true;
      dates = "weekly";
      options = "--delete-older-than ${cfg.keepGenerations}";
    };

    services.smartd.enable = lib.mkIf cfg.diskHealth.enable true;
    services.prometheus.exporters.smartctl = lib.mkIf cfg.diskHealth.enable {
      enable = true;
      listenAddress = cfg.diskHealth.exporterAddress;
    };
  };
}
