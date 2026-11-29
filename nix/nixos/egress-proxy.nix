# The proxy of a site at the proxy level, per ADR-1400. Squid forwards to the hosts of the allow-list only, for the
# listed sources only, with the cache and the unused features off. Over a public network it listens on WireGuard only.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;

  cfg = config.tabkit.egressProxy;
  wg = cfg.wireguard;

  # The nixpkgs release lags upstream, and the security fixes of 7.8 are in no earlier release.
  squid =
    if lib.versionOlder pkgs.squid.version "7.8" then
      pkgs.squid.overrideAttrs (_: {
        version = "7.8";
        src = pkgs.fetchurl {
          url = "https://github.com/squid-cache/squid/releases/download/SQUID_7_8/squid-7.8.tar.xz";
          hash = "sha256-Us1xb1aPrMvT4jfXf9NRjL/hVI36Lr2IcbWhEuirAGM=";
        };
      })
    else
      pkgs.squid;

  tunnelAddress = lib.head (lib.splitString "/" wg.address);
  open = [
    "0.0.0.0/0"
    "::/0"
  ];
  anyAddress = [
    ""
    "0.0.0.0"
    "::"
    "[::]"
  ];
  ports = list: lib.concatMapStringsSep " " toString list;
  bind = if lib.hasInfix ":" cfg.listenAddress then "[${cfg.listenAddress}]" else cfg.listenAddress;
in
{
  options.tabkit.egressProxy = {
    enable = mkOption {
      type = types.bool;
      default = false;
      description = "Whether the machine runs the egress proxy of the site.";
    };
    package = mkOption {
      type = types.package;
      default = squid;
      defaultText = lib.literalMD "Squid 7.8, or the nixpkgs release when it is newer";
      description = "The Squid package. The default carries the latest upstream security fixes.";
    };
    listenAddress = mkOption {
      type = types.str;
      example = "10.90.0.1";
      description = "The one address that Squid listens on. With WireGuard, it is the tunnel address of this host.";
    };
    port = mkOption {
      type = types.port;
      default = 3128;
      description = "The TCP port of the proxy.";
    };
    sources = mkOption {
      type = types.listOf types.str;
      default = [ ];
      example = [ "10.90.0.0/24" ];
      description = "The client addresses and ranges that the proxy admits. Squid denies every other source.";
    };
    domains = mkOption {
      type = types.listOf types.str;
      default = [ ];
      example = [
        ".github.com"
        "cache.nixos.org"
      ];
      description = "The upstream hosts that the proxy reaches, in the dstdomain form of Squid. A leading dot adds the subdomains.";
    };
    connectPorts = mkOption {
      type = types.listOf types.port;
      default = [ 443 ];
      description = "The target ports that a CONNECT request may name.";
    };
    httpPorts = mkOption {
      type = types.listOf types.port;
      default = [ 80 ];
      description = "The target ports of a plain HTTP request.";
    };
    wireguard = {
      enable = mkOption {
        type = types.bool;
        default = false;
        description = "Whether the clients reach the proxy through WireGuard, for a link over a public network.";
      };
      interface = mkOption {
        type = types.str;
        default = "wg-egress";
        description = "The name of the WireGuard interface.";
      };
      address = mkOption {
        type = types.str;
        default = "";
        example = "10.90.0.1/24";
        description = "The tunnel address of this host, with the prefix of the tunnel network.";
      };
      listenPort = mkOption {
        type = types.port;
        default = 51820;
        description = "The UDP port of WireGuard.";
      };
      privateKeyFile = mkOption {
        type = types.str;
        default = "";
        example = "/run/secrets/egress-proxy.key";
        description = "The private key of this host, in a file outside the Nix store.";
      };
      peers = mkOption {
        type = types.listOf (
          types.submodule {
            options = {
              publicKey = mkOption {
                type = types.str;
                description = "The public key of the client.";
              };
              allowedIPs = mkOption {
                type = types.listOf types.str;
                example = [ "10.90.0.2/32" ];
                description = "The tunnel address of the client.";
              };
            };
          }
        );
        default = [ ];
        description = "One peer for each node, server, and remote laptop.";
      };
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.sources != [ ];
        message = "tabkit.egressProxy: list the client addresses in `sources`. A proxy without them is an open proxy.";
      }
      {
        assertion = !(lib.any (s: lib.elem s open) cfg.sources);
        message = "tabkit.egressProxy: `sources` admits every address. A proxy without a source list is an open proxy.";
      }
      {
        assertion = !(lib.elem cfg.listenAddress anyAddress);
        message = "tabkit.egressProxy: `listenAddress` must be one address, not every address of the host.";
      }
      {
        assertion = cfg.domains != [ ];
        message = "tabkit.egressProxy: list the upstream hosts in `domains`.";
      }
      {
        assertion = wg.enable -> (wg.address != "" && cfg.listenAddress == tunnelAddress);
        message = "tabkit.egressProxy: with WireGuard, `listenAddress` is the tunnel address of `wireguard.address`.";
      }
      {
        assertion =
          wg.enable -> (wg.privateKeyFile != "" && !(lib.hasPrefix builtins.storeDir wg.privateKeyFile));
        message = "tabkit.egressProxy: `wireguard.privateKeyFile` must be a file outside the Nix store.";
      }
      {
        assertion = wg.enable -> wg.peers != [ ];
        message = "tabkit.egressProxy: list each client in `wireguard.peers`.";
      }
    ];

    services.squid = {
      enable = true;
      inherit (cfg) package;
      configText = ''
        acl clients src ${lib.concatStringsSep " " cfg.sources}
        acl targets dstdomain ${lib.concatStringsSep " " cfg.domains}
        acl connect_ports port ${ports cfg.connectPorts}
        acl http_ports port ${ports cfg.httpPorts}
        acl CONNECT method CONNECT
        acl unused_protocols proto URN FTP

        http_access deny !clients
        http_access deny manager
        http_access deny to_localhost
        http_access deny unused_protocols
        http_access deny CONNECT !connect_ports
        http_access deny !CONNECT !http_ports
        http_access allow targets
        http_access deny all

        http_port ${bind}:${toString cfg.port}
        cache deny all
        icp_port 0
        htcp_port 0
        forwarded_for delete
        httpd_suppress_version_string on

        cache_log stdio:/var/log/squid/cache.log
        access_log stdio:/var/log/squid/access.log
        pid_filename /run/squid.pid
        cache_effective_user squid squid
        coredump_dir /var/cache/squid
      '';
    };

    networking.wireguard.interfaces = lib.mkIf wg.enable {
      ${wg.interface} = {
        ips = [ wg.address ];
        inherit (wg) listenPort privateKeyFile;
        peers = map (p: { inherit (p) publicKey allowedIPs; }) wg.peers;
      };
    };

    # Squid binds the tunnel address before the interface has it, with networkd or without it.
    boot.kernel.sysctl = lib.mkIf wg.enable {
      "net.ipv4.ip_nonlocal_bind" = 1;
      "net.ipv6.ip_nonlocal_bind" = 1;
    };

    networking.firewall =
      if wg.enable then
        {
          allowedUDPPorts = [ wg.listenPort ];
          interfaces.${wg.interface}.allowedTCPPorts = [ cfg.port ];
        }
      else
        {
          allowedTCPPorts = [ cfg.port ];
        };
  };
}
