# The nixosTest of the egress proxy, per ADR-1400. A WireGuard client reaches the hosts of the allow-list through
# the proxy, and every other host, port, and source is denied. The module refuses each setting of an open proxy.
{
  pkgs,
  module,
  egress,
}:
let
  inherit (pkgs) lib;
  keys = import "${pkgs.path}/nixos/tests/wireguard/snakeoil-keys.nix";
  proxyKey = keys.peer0;
  clientKey = keys.peer1;
  proxyUrl = "http://10.90.0.1:3128";

  # The messages of the failed assertions, for one setting of the module.
  refusals =
    settings:
    let
      machine = pkgs.nixos {
        imports = [ module ];
        tabkit.egressProxy = settings // {
          enable = true;
        };
        boot.loader.grub.enable = false;
        fileSystems."/" = {
          device = "/dev/vda";
          fsType = "ext4";
        };
        system.stateVersion = "26.05";
      };
    in
    map (a: a.message) (lib.filter (a: !a.assertion) machine.config.assertions);
  refused = settings: refusals settings != [ ];

  base = {
    listenAddress = "192.168.1.2";
    sources = [ "192.168.1.0/24" ];
    domains = [ "allowed.test" ];
  };
  tunnel = base // {
    listenAddress = "10.90.0.1";
    wireguard = {
      enable = true;
      address = "10.90.0.1/24";
      privateKeyFile = "/run/keys/egress-proxy.key";
      peers = [
        {
          publicKey = clientKey.publicKey;
          allowedIPs = [ "10.90.0.2/32" ];
        }
      ];
    };
  };

  hosts = nodes: {
    networking.extraHosts = ''
      ${nodes.upstream.networking.primaryIPAddress} allowed.test denied.test
    '';
  };
  # The upstream answers plain HTTP on both ports, so a CONNECT to port 443 needs no certificate.
  site = name: {
    serverName = name;
    listen = [
      {
        addr = "0.0.0.0";
        port = 80;
      }
      {
        addr = "0.0.0.0";
        port = 443;
      }
    ];
    root = pkgs.writeTextDir "file" "${name}\n";
  };
  curl = "curl -sf -m 10 -x ${proxyUrl}";
in
assert refused (base // { sources = [ ]; });
assert refused (base // { sources = [ "0.0.0.0/0" ]; });
assert refused (base // { listenAddress = "0.0.0.0"; });
assert refused (base // { domains = [ ]; });
assert refused (tunnel // { listenAddress = "192.168.1.2"; });
assert refused (
  tunnel
  // {
    wireguard = tunnel.wireguard // {
      privateKeyFile = "${pkgs.writeText "key" proxyKey.privateKey}";
    };
  }
);
assert refused (
  tunnel
  // {
    wireguard = tunnel.wireguard // {
      peers = [ ];
    };
  }
);
assert refusals base == [ ];
assert refusals tunnel == [ ];
pkgs.testers.runNixOSTest {
  name = "egress-proxy";

  nodes = {
    # The upstream is only on the second network, so only the proxy reaches it.
    upstream = {
      virtualisation.vlans = [ 2 ];
      services.nginx = {
        enable = true;
        virtualHosts."allowed.test" = site "allowed.test";
        virtualHosts."denied.test" = site "denied.test";
      };
      networking.firewall.allowedTCPPorts = [
        80
        443
      ];
    };

    proxy =
      { nodes, ... }:
      {
        imports = [
          module
          (hosts nodes)
        ];
        virtualisation.vlans = [
          1
          2
        ];
        systemd.tmpfiles.rules = [
          "f+ /run/keys/egress-proxy.key 0400 root root - ${proxyKey.privateKey}"
        ];
        tabkit.egressProxy = tunnel // {
          enable = true;
          sources = [ "10.90.0.0/24" ];
        };
      };

    client =
      { nodes, ... }:
      {
        imports = [ egress ];
        virtualisation.vlans = [ 1 ];
        environment.systemPackages = [ pkgs.curl ];
        systemd.tmpfiles.rules = [
          "f+ /run/keys/egress-client.key 0400 root root - ${clientKey.privateKey}"
        ];
        networking.wireguard.interfaces.wg0 = {
          ips = [ "10.90.0.2/24" ];
          privateKeyFile = "/run/keys/egress-client.key";
          peers = [
            {
              inherit (proxyKey) publicKey;
              # Only proxy traffic enters the tunnel, per ADR-1400.
              allowedIPs = [ "10.90.0.1/32" ];
              endpoint = "${nodes.proxy.networking.primaryIPAddress}:51820";
              persistentKeepalive = 5;
            }
          ];
        };
        tabkit.egress = {
          enable = true;
          level = "proxy";
          proxy = proxyUrl;
        };
      };

    # On the same network as the client, but not a WireGuard peer.
    outsider = {
      virtualisation.vlans = [ 1 ];
      environment.systemPackages = [ pkgs.curl ];
    };
  };

  testScript =
    { nodes, ... }:
    ''
      start_all()
      upstream.wait_for_unit("nginx.service")
      proxy.wait_for_unit("squid.service")
      client.wait_for_unit("wireguard-wg0.target")
      outsider.wait_for_unit("multi-user.target")
      client.wait_until_succeeds("${curl} http://allowed.test/file", timeout=60)

      with subtest("Squid listens only on the tunnel address"):
          listen = proxy.succeed("ss -Hltn sport = :3128")
          assert "10.90.0.1:3128" in listen, listen
          assert "0.0.0.0:3128" not in listen and "*:3128" not in listen, listen

      with subtest("A host of the allow-list is reachable through the tunnel"):
          client.succeed("${curl} http://allowed.test/file | grep -q allowed.test")
          client.succeed("${curl} -p http://allowed.test:443/file | grep -q allowed.test")

      with subtest("Every other host and port is denied"):
          client.fail("${curl} http://denied.test/file")
          client.fail("${curl} -p http://denied.test:443/file")
          client.fail("${curl} -p http://allowed.test:80/file")
          client.fail("${curl} ftp://allowed.test/file")

      with subtest("A machine that is not a peer cannot use the proxy"):
          outsider.fail("curl -sf -m 5 -x http://${nodes.proxy.networking.primaryIPAddress}:3128 http://allowed.test/file")

      with subtest("The access log holds the client and the target"):
          access = proxy.succeed("cat /var/log/squid/access.log")
          assert "10.90.0.2" in access and "allowed.test" in access, access
          assert "TCP_DENIED" in access, access
    '';
}
