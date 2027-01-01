# tabkit

Opinionated checks, generators, and a Nix toolchain for a repository. A repo imports one [flake-parts](https://flake.parts) module at one tag, and adds only its language tools.

tabkit has one maintainer. It is free to use under the Apache License 2.0, and it makes no promise of support or compatibility. Every version is 0.y.z, and any release may break your gate.

## What it does

| Part | Holds |
| --- | --- |
| Dev shell | `just`, cocogitto, rumdl, gitleaks, dprint, the `tabkit` binary, `commit-range`, `tabkit-template`, nixd, and nixfmt, plus the tools of the repo |
| Git hooks | tabkit, rumdl, dprint, nixfmt, `just --fmt`, gitleaks, `cog verify`, `cog check`, and `just ci` |
| Checks | `lint-prose`, `lint-md`, `lint-secrets`, `lint-data`, `lint-nix`, `lint-just`, and `lint-workflows`. A repo with an input named `template` also gets `template-drift` |
| `formatter` | nixfmt |
| `systems` | `x86_64-linux`, the one system that tabkit is built and tested on |
| Opt-in flake modules | `template` adds the `templates` output and the `lint-scope` check. `bun`, `go`, and `shell` serve a repo with that part. `deploy` serves a repo that deploys its own machines. Each one has a check |
| NixOS modules | `server`, `mtls-gate`, `nix-cache`, `postgres`, `openbao`, `temporal`, `monitoring`, `cloudflare-origin`, `egress`, and `egress-proxy`, for the machines that a repo runs. Each one has a nixosTest |
| Binary cache | `nix-cache-push` in the dev shell, which `just cache-push` runs after the quality gate. The variables `NIX_CACHE_URL` and `NIX_CACHE_PUBLIC_KEY` of a repo turn it on |

## Getting started

1. Add flake-parts and tabkit as inputs, with tabkit at a release tag:

   ```nix
   inputs = {
     nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
     flake-parts = {
       url = "github:hercules-ci/flake-parts";
       inputs.nixpkgs-lib.follows = "nixpkgs";
     };
     tabkit = {
       url = "github:tabmadi/tabkit/v0.16.0";
       inputs.nixpkgs.follows = "nixpkgs";
       inputs.flake-parts.follows = "flake-parts";
     };
   };
   ```

2. Build the outputs with flake-parts, and import the module:

   ```nix
   outputs =
     inputs@{ flake-parts, tabkit, ... }:
     flake-parts.lib.mkFlake { inherit inputs; } {
       imports = [ tabkit.flakeModules.default ];
       perSystem = { pkgs, config, ... }: {
         tabkit.packages = [ pkgs.go ];
         checks.lint-go = config.tabkit.check "lint-go" [ pkgs.golangci-lint ] "golangci-lint run";
       };
     };
   ```

3. Keep the configs that the tools read in `.config/`: `cog.toml`, `dprint.json`, `gitleaks.toml`, and `rumdl.toml`.

## Configuration

| Option, under `perSystem` | Does |
| --- | --- |
| `tabkit.packages` | Adds the language tools of the repo to the dev shell |
| `tabkit.hooks` | Adds hooks in the git-hooks.nix format. Each one is enabled |
| `tabkit.compiler` | Puts a C compiler in the dev shell, for a cargo or cgo build |
| `tabkit.env` | Sets environment variables in the dev shell, beside the ones that tabkit sets |
| `tabkit.imageVersions` | Maps a Dockerfile `ARG`, such as `GO_VERSION`, to the version of the dev shell. The `image-versions` check fails on any other value |
| `tabkit.rules.enable` | Turns tabkit on or off. The default is on |
| `tabkit.rules.package` | Sets the tabkit binary |
| `tabkit.check` | Read only. Makes a check from a name, a list of tools, and a command |

## Opt-in flake modules

A repo imports one of these beside the default module only when it has the part. [ADR-1700](docs/adr/1700-opt-in-flake-modules.md) lists the options of each module.

`template` adds the `templates` output and the `lint-scope` check. A repo imports it from its `template/` folder, so a copy of the repo never loads it:

```nix
# template/scope.nix
{ inputs, ... }:
{
  imports = [ inputs.tabkit.flakeModules.template ];
  tabkit.template = {
    description = "A Go application";
    welcomeText = ''
      # A new project

      1. Run `nix develop`.
    '';
  };
}
```

`bun` puts Bun and bun2nix in the dev shell, and adds the hook that keeps `bun.nix` in step with `bun.lock`. Its check helper gives a check the locked `node_modules`:

```nix
imports = [
  tabkit.flakeModules.default
  tabkit.flakeModules.bun
];
perSystem = { pkgs, config, ... }: {
  checks.test = config.tabkit.bun.check "test" [ pkgs.bun ] "bun test";
};
```

`deploy` deploys each `nixosConfiguration` of the repo with deploy-rs. A deploy that loses SSH rolls back by itself:

```nix
imports = [ tabkit.flakeModules.deploy ];
tabkit.deploy.nodes.host.hostname = "203.0.113.10";
```

## Template pins

A repo made from a template pins that template as the input `template` of `flake.nix`, with `flake = false`. `flake.lock` holds the commit. The template lists the files that a copy keeps identical in its own `template/shared.txt`.

| Command | Does |
| --- | --- |
| `tabkit-template pin <rev>` | Pins the input `template` to one commit, then seeds the cache |
| `tabkit-template seed [--check]` | With `TABKIT_CACHE_URL` set, pushes every locked input that the cache lacks, for an offline runner. `--check` lists them and fails |
| `tabkit-template drift` | Lists each shared file that differs from the pinned commit, and fails when one does |
| `tabkit-template sync` | Copies each shared file that differs from the pinned commit |
| `tabkit-template source-url` | Prints the clone URL of the template |
| `tabkit template-drift` | Compares every file with every version in the history of the template, per [ADR-2500](docs/adr/2500-template-drift.md). It never trusts the pin, and no gate runs it |

A project lists the shared files that it changed on purpose in `.config/template-keep.txt`, one path for each line, and `drift` and `sync` skip them. The `template-drift` check runs `drift` in the sandbox, so a shared file that differs fails `nix flake check`. A repo with its own `template/shared.txt` is a template, the source of its shared files, so the check is off there by default.

`tabkit template-drift` is for an update. It fetches the template with its full history, or reads the clone of `--source`. It compares with the pin, or with the commit of `--to`. Each file is current, at the pin, behind or ahead of the pin, changed, missing, deleted, or renamed. `--name TEMPLATE=PROJECT` and `--path TEMPLATE=PROJECT` give the names and path prefixes that the project changed. `--keep` names a path that the project decides on its own. It exits with 1 while a file needs a look:

```bash
tabkit template-drift --to <new> --name example.com=acme.io --path .github/=.forgejo/
```

## NixOS modules

A repo that runs its own machines on NixOS imports a module in its host configuration. The toolchain module never loads them. [ADR-1600](docs/adr/1600-nixos-modules.md) and [ADR-1800](docs/adr/1800-self-hosted-machines.md) list the options of each module.

`server` sets SSH with keys only, the nftables firewall, and Nix with flakes. Each service of the machine runs on the host, per ADR-1800:

```nix
modules = [
  tabkit.nixosModules.server
  tabkit.nixosModules.postgres
  {
    tabkit.server = {
      enable = true;
      adminKeys = [ "ssh-ed25519 AAAA... admin" ];
    };
    tabkit.postgres = {
      enable = true;
      address = "127.0.0.1";
      backup.enable = true;
    };
  }
];
```

`mtls-gate` puts nginx in front of a local service. A request reaches the service only with a client certificate that one CA signs, and only from a listed address:

```nix
nixosConfigurations.host = nixpkgs.lib.nixosSystem {
  system = "x86_64-linux";
  modules = [
    tabkit.nixosModules.mtls-gate
    {
      networking.nftables.enable = true;
      tabkit.mtlsGate.signer = {
        address = "10.20.0.30";
        port = 8443;
        upstream = "http://127.0.0.1:8080";
        certificate = ./pki/signer.crt;
        key = "/run/secrets/signer.key";
        clientCa = ./pki/ca.crt;
        allowFrom = [ "10.20.0.10" ];
      };
    }
  ];
};
```

The key is a path at run time, such as a file that sops-nix writes. The module refuses a key path in the Nix store.

## The binary cache

`nix-cache` serves the paths that CI builds, from a bucket on SeaweedFS, and mirrors the public cache for one network. [ADR-2300](docs/adr/2300-binary-cache.md) lists its options:

```nix
modules = [
  tabkit.nixosModules.nix-cache
  {
    tabkit.nixCache = {
      enable = true;
      domain = "cache.example.com";
      githubOwners = [ "example" ];
      signingKeyFile = "/run/secrets/nix-cache.key";
      s3.accessKeyFile = "/run/secrets/s3-access";
      s3.secretKeyFile = "/run/secrets/s3-secret";
      mirror.domain = "mirror.example.com";
      mirror.signingKeyFile = "/run/secrets/nix-mirror.key";
    };
  }
];
```

The host needs DNS names for `domain`, `s3.<domain>`, and the mirror. A repo turns the cache on with the repository variables `NIX_CACHE_URL`, such as `https://cache.example.com`, and `NIX_CACHE_PUBLIC_KEY`. A workstation adds the same two values to `nix.conf`:

```text
extra-substituters = https://cache.example.com
extra-trusted-public-keys = cache.example.com-1:<public key>
```

## Network egress

A machine reads internal mirrors at four levels: `direct`, `proxy`, `internal`, and `airgap`, per [ADR-1300](docs/adr/1300-network-egress.md). The file `/etc/tabkit/egress.env` holds the level, the proxy, and the bypass list. The dev shell loads it.

On NixOS, `egress` writes the file, loads it into the Nix daemon, Docker, and the listed units, and installs the site CA:

```nix
modules = [
  tabkit.nixosModules.egress
  {
    tabkit.egress = {
      enable = true;
      level = "proxy";
      proxy = "http://proxy.example.net:3128";
      noProxy = [ "forge.internal" "registry.internal" ];
      substituters = [ "https://cache.internal" ];
      trustedPublicKeys = [ "cache.internal-1:<public key>" ];
    };
  }
];
```

At `internal` and `airgap`, the listed caches are the only substituters. A proxy URL with credentials goes into `environmentFile`, outside the Nix store.

A site that runs its own proxy imports `egress-proxy`, per [ADR-1400](docs/adr/1400-egress-proxy.md). Squid forwards only to the listed hosts and only for the listed sources, with the cache off. Over a public network, it listens only on its WireGuard address:

```nix
modules = [
  tabkit.nixosModules.egress-proxy
  {
    tabkit.egressProxy = {
      enable = true;
      listenAddress = "10.90.0.1";
      sources = [ "10.90.0.0/24" ];
      domains = [ ".github.com" "cache.nixos.org" ".docker.io" ];
      wireguard = {
        enable = true;
        address = "10.90.0.1/24";
        privateKeyFile = "/run/secrets/egress-proxy.key";
        peers = [ { publicKey = "<node key>"; allowedIPs = [ "10.90.0.2/32" ]; } ];
      };
    };
  }
];
```

Each client sets `proxy = "http://10.90.0.1:3128"` in `tabkit.egress`, and its WireGuard peer for the proxy allows only `10.90.0.1/32`.

On another machine, run `tabkit-ops egress setup <level> [proxy-url]`. It stages the egress file, writes the systemd drop-ins and the Docker build settings, and prints the install commands that need root. Without a level, it checks the file that is there. It also checks that a loopback proxy answers at the Docker bridge, and that `daemon.json` holds no other proxy. `tabkit-ops egress env` prints the settings as shell exports.

`tabkit-ops egress talos [bypass-entry...]` prints the Talos machine config patch of the proxy, with both letter cases and the bypass list of this machine. Add the API endpoint and the node addresses of the cluster as entries.

`tabkit-ops bundle export <file> --key <key> --images <list> [installable...]` writes a signed Nix closure, the flake inputs, each image in the `dir` format of skopeo, which keeps its digest, and a git bundle. `tabkit-ops bundle import <file> --registry <host> --forge <url>` loads them inside the site. The site trusts the public half of the key. `tabkit-ops bundle sync <list> --registry <host> [--plain-http] [--authfile <file>]` copies each image of the list that the registry lacks, straight from upstream, and keeps each digest.

`tabkit-ops image-audit <env> [--list <file>]` fails when a pod of the environment runs an image that `infra/local/image-refs.txt` misses. `--list` adds more references, such as the node images of a site bundle. `TABKIT_CLUSTER_STRICT=1` makes `tabkit-ops cluster up` sync only the repositories of that list.

`tabkit-ops commit-links [--since <N>d]` lists the commits of the last 30 days, or N days, that no issue covers. An issue covers a commit when its text names the SHA, or when the title of the commit has `#N`. A pull request also covers its commits when it names an issue, or when an issue names it. Releases, pin updates, submodule pointers, `chore(deps)`, and CI promotions are exempt. The command reads the forge of the `origin` remote: GitHub through `gh`, and Forgejo with `FORGE_TOKEN` from the environment or `.env`. It only prints, and it always exits 0.

## Checks and generators

The `tabkit` binary is in the dev shell of every repo that imports the module.

### Rule groups

| Group | Checks |
| --- | --- |
| `simple` | Punctuation, contractions, Latin abbreviations, complex words, emoji, and sentence length in prose, comments, and UI strings |
| `construct` | Intensifiers, hedges, meta-commentary, chronology, status words, planned work, and dated headings |
| `char` | The em dash, en dash, ellipsis, and curly quotes, in every text file |
| `comment` | Block length, paragraphs, commented-out code, author lines, banners, uncited `TODO`s, and doc comments that restate the name |
| `adr` | The header, the one-sentence Decides line, the index, references, Related, the section order, the ADR number register, and the adoption, deferral, and tool registers. The Decides line is not a list of contents. Related lists the ADRs that the body cites, and no other |
| `docs` | Genre directories, the docs root, repeated filenames, single-file directories, untracked links, documents that repeat the ADR set, and the security standing. A document has no repeated paragraph, and a research note has its date |
| `requirement` | In `requirements.md` and `docs/requirements/`: the prefix, the row form, the EARS keyword, and an ID that a test cites. A test cites an ID in its name, a subtest or case name, the comment directly above it, its title, or a Playwright tag. The rules act only when a requirements file exists |
| `annotation` | A `(CI: <task>)` annotation names a recipe in `justfile` |
| `e2e` | A quarantined end-to-end test names the issue that tracks its fix |
| `frontend` | Message catalogues agree, classes are direction-neutral, tokens meet WCAG contrast, and fixtures are typed against an SDK |
| `sql`, `alert`, `api`, `edge`, `naming` | Personal-data tags, alert severities and descriptions, API audience, prefixes, and the version header, edge access rules, and resource names |
| `helm`, `gitops`, `service`, `project` | Chart versions, environment overlays, the artifacts of each service, and the identity of a copied project |
| `go`, `money` | Go call layout, one Go module, Temporal activity registration, declared service dependencies, and the money type in specs, Go, and TypeScript |
| `kube` | Rendered workloads fit the limit ranges and quotas of their namespaces |
| `workflow` | A workflow step calls a `just` recipe and holds no pipeline logic, and a job runs on a label that the runner config offers |
| `image` | An image reference or a workflow action does not float. A production values file pins each image by digest, and an action pin names its version |
| `script` | A script prints status through its log library |
| `version` | `flake.nix` and `go.mod` or `pyproject.toml` name the same version line |
| `just` | Every public recipe has a doc comment |

`comment/workaround` checks that a workaround names its pin or a recent check date. Each rule acts only when its input exists. `tabkit rules` lists every rule ID, and `tabkit gen --list` lists every generator. `tabkit fix` applies the safe fixes. `tabkit affected` prints the services, apps, and libraries that a diff touches, as JSON. Comments are read in Go, TypeScript, JavaScript, Rust, Python, GDScript, shell, TOML, YAML, and SQL.

### Getting started

Install tabkit with cargo, at a release tag:

```bash
cargo install --locked --git https://github.com/tabmadi/tabkit --tag v0.8.0
```

Or add it as a flake input:

```nix
inputs.tabkit = {
  url = "github:tabmadi/tabkit/v0.8.0";
  inputs.nixpkgs.follows = "nixpkgs";
};
```

Then run `tabkit check` at the root of a repository. Each finding is one line: `path:line: rule: message`.

### Configuration

tabkit reads `.config/tabkit.toml`. An empty or missing file runs every rule with its defaults. [Configuration](docs/reference/configuration.md) lists the keys.

## Platform commands

A platform repo adds the `tabkit-platform` package to its dev shell. `tabkit-ops list` prints the commands, and `tabkit-ops <command>` runs one in the current repository. A small repo never builds this package, per [ADR-1200](docs/adr/1200-platform-commands.md).

## Decisions

The ADRs in [docs/adr](docs/adr/README.md) record every decision and the reason for it.

## License

Apache License 2.0. See [LICENSE](LICENSE).
