# ADR-1400: Egress proxy

- **Status:** Accepted
- **Related:** [ADR-1300](1300-network-egress.md), [ADR-1600](1600-nixos-modules.md)
- **Decides:** Clients read one `http://` CONNECT proxy, a site proxy is Squid, and a link over a public network is kernel WireGuard.

## Context

[ADR-1300](1300-network-egress.md) sets the four egress levels and the egress file. It does not choose the proxy that the `proxy` level reads, or the network path to that proxy. Its rules require a new decision for each new tool for egress.

A site reaches its proxy in one of four ways. Each repo that tabkit serves can meet any of them, and a laptop can move between them.

| Scenario | The proxy | The path from a client to the proxy |
| --- | --- | --- |
| A corporate network | The network owner runs it | The site network |
| A developer laptop | A proxy client on the laptop | The loopback address and the Docker bridge |
| A site proxy on a private network | The site runs it | A private network, VLAN, or VPC |
| A site proxy on another host | The site runs it | The public internet |

tabkit does not support a proxy behind a network that detects and blocks the link to it. Such a site runs at the `internal` or `airgap` level.

The decision drivers:

1. **Every client works.** The Nix daemon, git, Docker, BuildKit, containerd, Talos, Go programs, and Bun all read the same egress file.
2. **A new tool wins on a driver that the others fail.** This is driver 2 of [ADR-1300](1300-network-egress.md). Each new component is a cost to run and to patch.
3. **No third-party service at run time.** A pull of an image or a Git fetch never depends on a service that the site does not run.
4. **One allow-list.** One place decides which upstream hosts the site reaches.
5. **A low exit cost.** A change of the proxy or of the link changes no client.
6. **A proof.** A nixosTest proves each refusal, per [ADR-1600](1600-nixos-modules.md).

## Considered options

### The proxy URL scheme

The scheme is decided first, because it limits the servers and the links that are possible.

| Option | curl, Nix, git | Go programs | Bun | Docker daemon | Verdict |
| --- | --- | --- | --- | --- | --- |
| **`http://` with CONNECT** | Yes | Yes | Yes | Yes | **Chosen. It is the only scheme that every client supports and documents. TLS stays end to end between the client and the upstream** |
| `https://`, TLS to the proxy | Yes | Yes, but no client certificate from the environment | Not documented | Not documented | Rejected on driver 1. Each client also needs the proxy CA |
| `socks5://` | Yes, and the client resolves names | Yes, and the proxy resolves names | Ignored | Not documented | Rejected on driver 1. One URL resolves names in two ways across the fleet |
| `socks5h://` | Yes | Yes | Ignored | Not documented | Rejected on driver 1 |
| `ALL_PROXY` in place of the two scheme variables | Yes | Not read | Yes | Not read | Rejected on driver 1 |

Sources:

- curl schemes and the versions that added them: [CURLOPT_PROXY](https://curl.se/libcurl/c/CURLOPT_PROXY.html). Nix leaves the proxy to libcurl: [filetransfer.cc](https://github.com/NixOS/nix/blob/master/src/libstore/filetransfer.cc).
- Go schemes and the `socks5` as `socks5h` rule: [`net/http` transport.go](https://github.com/golang/go/blob/master/src/net/http/transport.go). Go reads no `ALL_PROXY`: [`x/net` httpproxy](https://github.com/golang/net/blob/master/http/httpproxy/proxy.go).
- containerd reads the environment: [registry.go](https://github.com/containerd/containerd/blob/main/core/remotes/docker/registry.go).
- Bun ignores a SOCKS value: [Bun fetch](https://bun.com/docs/runtime/networking/fetch). The Docker daemon shows `http://` only: [Docker daemon proxy](https://docs.docker.com/engine/daemon/proxy/).

### The proxy server

A site that runs its own proxy needs CONNECT, plain HTTP forwarding, and an allow-list of CONNECT targets.

| Option | CONNECT allow-list | NixOS | Verdict |
| --- | --- | --- | --- |
| **Squid 7** | `dstdomain` and port ACLs | `services.squid` | **Chosen. It has the standard allow-list, a nixpkgs module, and the widest use. Its security record binds the conditions below** |
| g3proxy | Host and port filters on each server | `services.g3proxy` | **Runner-up.** It is Rust, with mTLS listeners. It loses on driver 2: a smaller community and docs that are partly in Chinese only |
| Smokescreen | YAML roles with an enforce mode | No package | Rejected on driver 2. The site writes and keeps its own package and unit |
| tinyproxy | A filter file | `services.tinyproxy` | Rejected. Its HTTP parser has open CVEs past its latest release |
| Envoy | Hand-built `connect_matcher` routes | `services.envoy` | Rejected on driver 2. CONNECT is off by default, and its docs warn that a wrong setup opens security holes |
| HAProxy, Traefik | None | Yes | Rejected. Neither acts as a forward proxy for CONNECT |
| nginx CONNECT module, Caddy `forwardproxy` | Partial | A custom build | Rejected. Neither is maintained |
| Cilium `toFQDNs` | DNS answers, not CONNECT | Not applicable | Rejected. It serves only pods, and it does not parse CONNECT. It stays the pod policy that permits only the proxy |

A cache gives nothing here. Almost every upstream serves HTTPS, so the proxy sees only tunnels. The Nix cache and the registry mirror of [ADR-1300](1300-network-egress.md) cache at the protocol layer.

Sources:

- The nixpkgs modules: [nixos/modules/services/networking](https://github.com/NixOS/nixpkgs/tree/master/nixos/modules/services/networking). g3proxy features: [g3proxy README](https://github.com/bytedance/g3/blob/master/g3proxy/README.md). Smokescreen: [stripe/smokescreen](https://github.com/stripe/smokescreen).
- Squid advisories: [squid-cache security advisories](https://github.com/squid-cache/squid/security/advisories). The audit of Squid: [Joshua Rogers](https://joshua.hu/squid-security-audit-35-0days-45-exploits).
- Envoy CONNECT: [Envoy upgrades](https://www.envoyproxy.io/docs/envoy/latest/intro/arch_overview/http/upgrades). Cilium L7 policy: [Cilium docs](https://docs.cilium.io/en/latest/security/policy/layer7/).

### The link over a public network

The proxy URL is plain HTTP, so the security of the link sits below it.

| Option | Talos | Extra component | Verdict |
| --- | --- | --- | --- |
| **Kernel WireGuard** | The native `WireguardConfig` document | None | **Chosen. Both ends configure it natively. The tunnel address of a peer is its identity, so the proxy needs no password** |
| TLS to the proxy | Not needed | None | Runner-up. It fails the scheme above |
| Tailscale with Headscale | An `extra` extension | Headscale | Rejected on driver 2. A control plane for one hub link |
| Netbird | A `contrib` extension | Management, signal, and relay | Rejected on driver 2. Three server parts, and the server code is AGPLv3 |
| Nebula | A `contrib` extension | Lighthouse and its own CA | Rejected on driver 2 |
| strongSwan IPsec | Not in the extension catalogue | None | Rejected. Talos has no path for it |
| autossh, stunnel, ghostunnel | A pod on each node | A pod on each node | Rejected. A workload sits on the path that pulls images |
| Talos KubeSpan | Native | The discovery service | Rejected on driver 3. The hosted service is a third party, and the code is BSL with no use grant |
| Cilium WireGuard to an external host | None | External Workloads | Rejected. Cilium deprecates the feature, and its egress gateway does not encrypt the external hop |

Sources:

- Talos WireGuard: [WireguardConfig](https://docs.siderolabs.com/talos/v1.14/reference/configuration/network/wireguardconfig.md). The extension tiers: [siderolabs/extensions](https://github.com/siderolabs/extensions).
- The discovery service licence: [LICENSE](https://github.com/siderolabs/discovery-service/blob/main/LICENSE). Headscale scope: [juanfont/headscale](https://github.com/juanfont/headscale). Netbird licence: [LICENSE](https://github.com/netbirdio/netbird/blob/main/LICENSE).
- Cilium WireGuard: [Cilium docs](https://docs.cilium.io/en/stable/security/network/encryption-wireguard/).

The sources were read on 2026-11-29.

## Decision

**Every client reads one `http://` URL.** The egress file holds the URL in `HTTP_PROXY`, `HTTPS_PROXY`, and their lowercase forms. It never holds `ALL_PROXY` or a SOCKS or `https://` URL.

**Each scenario has one setup.**

| Scenario | The setup |
| --- | --- |
| A corporate network | The egress file names the corporate proxy. A proxy that inspects TLS gives its CA to `caFile` |
| A developer laptop | The egress file names the loopback port of the local proxy client. The client listens on the Docker bridge address too |
| A site proxy on a private network | The proxy host imports `nixosModules.egress-proxy` and listens on its private address |
| A site proxy on another host | The proxy host listens only on its WireGuard address. Each client is a WireGuard peer of it |

**A site proxy is `nixosModules.egress-proxy`.** It runs Squid with the cache off. It enables no URN, ICP, FTP, cache digests, ICAP, ESI, or auth helper. Squid allows CONNECT only to the hosts and ports of the allow-list, and plain HTTP only to the hosts of the allow-list. Squid writes each request to the access log with its client address and its target host. The module pins a Squid release with the latest upstream security fixes, ahead of nixpkgs when needed.

**The client address is the identity.** Squid admits only the addresses of the listed peers or networks. A proxy with a public address and no allow-list of sources is an open proxy, and the module refuses it.

**WireGuard is a hub.** The proxy host has one peer for each node, server, and remote laptop. Each spoke has one peer, with `allowedIPs` set to the proxy address only. So only proxy traffic enters the tunnel. On a Talos node, the route to the proxy sets the node tunnel address as its source. Pod traffic then leaves through the node route and reaches the proxy from an allowed address.

**tabkit-ops writes the Talos patch.** `tabkit-ops egress talos` prints the proxy variables in both letter cases, in the `machine.env` form that Talos accepts from v1.13. The bypass list comes from the bypass function of [ADR-1300](1300-network-egress.md), the same as for every other client. The WireGuard interface of a node is a second patch, which the site writes with its keys.

**The bypass function writes each name without a leading dot.** A leading dot matches subdomains only in Go and Docker, and the name and its subdomains in curl and Bun. A bare name matches the name and its subdomains in all four. So the function strips a leading dot from each site entry.

**A developer chooses the level with one command.** `tabkit-ops egress setup <level> [proxy-url]` stages the egress file for the machine, and the person installs it as root. With a loopback proxy, the check sends a CONNECT to the address of the Docker bridge, where a container reaches the proxy. It also reports a `proxies` block in `daemon.json` that differs from the egress file, because Docker reads that block before the environment.

**g3proxy replaces Squid on a trigger.** The trigger is a Critical advisory of Squid in a feature that the module keeps on. Clients read only `http://<proxy-address>:3128`, so the swap changes the proxy host and no client.

## Consequences

A site that runs its own proxy adds one component, the proxy host. WireGuard adds no component, because both the Talos kernel and NixOS have it.

Squid carries the weakest security record of the candidates. The module keeps its unused features off and tracks upstream releases. The swap trigger to g3proxy is the exit.

WireGuard keys are static. A rotation changes both ends, and a revocation removes a public key from the proxy host. The private key of a Talos node is in its machine config, so the secret handling of the machine config covers it.

The nixosTest proves the link between NixOS machines. It does not run Cilium. The route of pod traffic into the node tunnel under Cilium host routing is proved on a deployed cluster.

A short service name such as `kubernetes.default` matches no bypass entry, because no client resolves a name before it matches. So the request goes to the proxy, and the allow-list denies it. A workload uses the full `.svc` name.

Node.js, Python requests, and wget do not match a CIDR entry in `NO_PROXY`. A site that runs them lists the internal addresses by name.

A network that detects WireGuard blocks the link, and tabkit offers no obfuscated transport. A site on such a network fills its mirrors with a bundle.

## Rules

- Every client reads one `http://` CONNECT proxy URL. The egress file holds no `ALL_PROXY`, no SOCKS URL, and no `https://` proxy URL. `(CI: ci)`
- A site that runs its own proxy uses `nixosModules.egress-proxy`, which runs Squid with the cache off.
- The proxy module enables no URN, ICP, FTP, cache digests, ICAP, ESI, or auth helper.
- Squid allows only the hosts and ports of the allow-list, and only from the listed sources. The module refuses a proxy with no source list. `(CI: ci)`
- A proxy on another host over a public network listens only on its WireGuard address. `(CI: ci)`
- Each WireGuard spoke sets `allowedIPs` to the proxy address only.
- The Talos proxy patch comes from tabkit-ops, with its bypass list from the bypass function.
- The bypass function writes each name without a leading dot. `(CI: ci)`
- `tabkit-ops egress setup` checks that a loopback proxy answers CONNECT at the address of the Docker bridge.
- A Critical Squid advisory in a feature that the module keeps on moves the proxy host to g3proxy.
- The nixosTest `egress-proxy` proves the proxy level through WireGuard, and each refusal of `nixosModules.egress-proxy`. `(CI: ci)`
