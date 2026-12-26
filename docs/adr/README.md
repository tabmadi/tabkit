# Architecture Decision Records

Each ADR has a one-sentence **Decides** line and ends with a flat **Rules** section. This table lists the Decides line of every ADR.

| ADR | Decides |
| --- | --- |
| [0000](0000-foundations.md) | tabkit is one tagged flake for the checks, the generators, and the Nix toolchain, and every decision is an ADR |
| [0001](0001-documentation-conventions.md) | The writing rules for every text in the repo: Simple English on the ASD-STE100 model |
| [0100](0100-toolchain.md) | Nix pins every tool and runs every check through this repo's own module, `just` runs every task, and Zed is the supported editor |
| [0112](0112-release-and-versioning.md) | Every version is 0.y.z with a plain tag, any release may break a repository, and a repository pins a tag in its flake input |
| [1100](1100-scope.md) | tabkit checks and generates from repository files, in rule groups that need their input, with citations and paths from each project |
| [1200](1200-platform-commands.md) | The platform commands ship as the `tabkit-ops` binary in the `tabkit-platform` package, and a project holds only its data and its own logic |
| [1300](1300-network-egress.md) | Machines read internal mirrors at four egress levels, and one file per machine holds the egress settings |
| [1400](1400-egress-proxy.md) | Clients read one `http://` CONNECT proxy, a site proxy is Squid, and a link over a public network is kernel WireGuard |
| [1500](1500-module.md) | tabkit is one flake-parts module that sets the base dev shell, the shared hooks, and the shared checks, and a repo extends it through options |
| [1600](1600-nixos-modules.md) | tabkit ships opt-in NixOS modules for the machines that a repo runs, and a nixosTest in CI proves each refusal of each module |
| [1700](1700-opt-in-flake-modules.md) | Nix code that only some repos share ships as an opt-in flake-parts module, with a check that runs it on a fixture |
| [1800](1800-self-hosted-machines.md) | A machine runs its services on the host, with the server base and the deploy of tabkit, and a test proves each refusal |
| [2100](2100-shell-module.md) | The opt-in `shell` module adds shfmt, shellcheck, and a format hook for a repo that keeps shell scripts |
| [2200](2200-architecture.md) | tabkit is one Rust binary that parses a repository once into a model and runs built-in rules with stable IDs over it |
| [2300](2300-binary-cache.md) | A repo with two variables uses a binary cache on niks3 and S3, CI pushes with OIDC, and other repos run as before |
| [2400](2400-go-module.md) | The opt-in `go` module ships the ruleguard rules and a golangci-lint wrapper that gives a repo config their store path |
| [2500](2500-template-drift.md) | `tabkit template-drift` compares every file of a project with every version in the history of its template, on demand, and it gates nothing |

A new ADR starts from [`_template.md`](_template.md).
