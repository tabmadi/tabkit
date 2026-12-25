# ADR-1800: Self-hosted machines

- **Status:** Accepted
- **Related:** [ADR-1600](1600-nixos-modules.md), [ADR-1700](1700-opt-in-flake-modules.md)
- **Decides:** A machine runs its services on the host, with the server base and the deploy of tabkit, and a test proves each refusal.

## Context

A repo that runs one machine without an orchestrator needs the same parts each time. It needs a hardened server, a way to give each service its secrets, and a deploy that cannot lock the operator out.

A pilot ran these parts on one dedicated server with a copy of the code in its own repo. It proved each part on the real machine. A deploy with a broken firewall rolled back by itself. A NixOS release upgrade passed only as a deploy for the next boot and a reboot, because a live switch failed. The pilot code names its own services, so no other repo can import it.

A machine of this kind runs one product. The app holds the credentials of its data. So a wall between the app and its database does not protect the data from a broken app. The backups off the machine protect it. A product that needs walls between its own parts runs on a platform, not on one machine.

The drivers:

1. **Any machine.** The parts run on any machine that boots NixOS, a VPS without KVM included, with nothing to size by hand.
2. **Recoverable data.** A broken service cannot delete the backups, which live off the machine.
3. **Safe deploy.** A deploy that breaks SSH or the network rolls back with no action from a person.
4. **No secret in the store.** A secret value never enters the Nix store, which every user of the machine can read.
5. **Tested.** A test in CI boots the parts and asserts each refusal, per [ADR-1600](1600-nixos-modules.md).
6. **Small repo code.** A repo states its services and nodes, not the code that makes them.

### The services

| Option | 1 Any machine | 5 Tested | 6 Small repo code | Verdict |
| --- | --- | --- | --- | --- |
| microVMs with microvm.nix | No. Each guest needs KVM, and its memory is fixed at start | Partly. The guests boot only nested, so the test cannot run on a CI runner | No. A repo declares guests, flows, and secret shares | Rejected on drivers 1 and 5. It is the next candidate when one machine runs parts that must not reach each other |
| NixOS containers, on systemd-nspawn | Yes | Yes | No. Each container needs a private network, flows, and hardening that is not on by default | Rejected on driver 6. They share the kernel, and the NixOS maintainers do not call them a security boundary |
| Incus or libvirt VMs, with a separate guest config | No. They need KVM | Partly. The guest is not one NixOS system of the flake | No | Rejected on drivers 1 and 6 |
| **Every service on the host** | **Yes** | **Yes. The host boots as one VM in a nixosTest** | **Yes. Each service is a NixOS service** | **Chosen. Driver 2 is met by backups off the machine** |

### The secrets

| Option | 4 No secret in the store | 6 Small repo code | Verdict |
| --- | --- | --- | --- |
| The module runs sops-nix itself | Yes | Yes, for a repo on sops-nix. A repo on agenix or another tool cannot use it | Rejected. It ties every repo to one tool |
| A service fetches its secrets from a vault | Yes | No. Each service needs a vault client and a bootstrap credential | Rejected for the base. A repo can still add it |
| **The module takes a path at run time for each secret, and systemd reads it when the service starts** | **Yes. The module refuses a path in the store** | **Yes. Any tool that writes a file works** | **Chosen** |

### The deploy

| Option | 3 Safe deploy | 5 Tested | 6 Small repo code | Verdict |
| --- | --- | --- | --- | --- |
| `nixos-rebuild --target-host` | No. A broken firewall locks the operator out | Yes | Yes | Rejected |
| Colmena | No. Its docs name no rollback when the connection is lost | Yes | Yes. It suits a fleet | Rejected. Driver 3 fails |
| comin, which pulls from git on the machine | Partly. The operator reverts a commit, and the machine must still reach git | Yes | Yes | Rejected. A lockout needs the console |
| **deploy-rs** | **Yes. Magic rollback waits for a new SSH connection, and rolls back without one** | **Yes. Its checks validate each node, and its own nixosTests cover the deploy** | **Yes** | **Chosen** |

Sources:

- microvm.nix runs each guest under a hypervisor with its own kernel: [microvm.nix README](https://github.com/microvm-nix/microvm.nix).
- NixOS containers are not a security boundary, and keep access to the Nix daemon: [NixOS Discourse, NixOS containers and security](https://discourse.nixos.org/t/nixos-containers-what-security-concern-are-there-when-switching-from-docker/79715).
- deploy-rs has magic rollback and checks for the deploy: [deploy-rs README](https://github.com/serokell/deploy-rs).
- A comparison of the deploy tools by their users: [NixOS Discourse, evaluating NixOps, deploy-rs, and nixos-rebuild](https://discourse.nixos.org/t/deployment-tools-evaluating-nixops-deploy-rs-and-vanilla-nix-rebuild/36388).
- Colmena deploys to hosts that run NixOS, over SSH: [Colmena manual](https://colmena.cli.rs/0.2/print.html).
- comin polls git and switches the machine: [NixOS Discourse, Comin](https://discourse.nixos.org/t/comin-git-push-nixos-machines/40688).

## Decision

**The server base is `nixosModules.server`.** It sets SSH with keys only, the nftables firewall, and Nix with flakes and a weekly garbage collection.

| Option, under `tabkit.server` | Sets |
| --- | --- |
| `enable` | Whether the machine takes the base |
| `adminKeys` | The SSH public keys that log in as root |
| `keepGenerations` | How long the garbage collection keeps an old generation, so a rollback can reach it |

**The deploy is `flakeModules.deploy`.** It is an opt-in flake module of [ADR-1700](1700-opt-in-flake-modules.md), because a deploy is a flake output, not a NixOS option. Each node deploys one NixOS machine of the flake with deploy-rs, with magic rollback and auto rollback on. The checks of deploy-rs become checks of the repo. A node with `check = false` deploys, but stays out of those checks. A QEMU copy of a real node uses it, because each check evaluates the whole machine, and the real node already proves the same modules. `nix flake check` also evaluates every machine under `nixosConfigurations`, so a QEMU copy lives under another output, and `machine` names it.

| Option, under `tabkit.deploy.nodes.<name>` | Sets |
| --- | --- |
| `hostname` | The address that the deploy connects to |
| `machine` | The attribute path of the NixOS machine that the node runs, by default `nixosConfigurations.<name>` |
| `sshUser` and `sshOpts` | How the deploy logs in |
| `activationTimeout` | The time for an activation, by default 900 seconds, so a restart of every service fits |
| `confirmTimeout` | The time that the node waits for a new SSH connection before it rolls back, by default 300 seconds |

**The first deploy after an install changes nothing.** A rollback of deploy-rs reactivates the previous generation with the activation script of deploy-rs. A generation that the installer made has no such script, so a rollback to it fails and the machine stays on the broken config. A QEMU copy of a host proved this.

**A release upgrade of NixOS is a deploy for the next boot, then a reboot.** A live switch across releases can fail, as the pilot found. Run `deploy --boot`, then reboot the machine.

**Each module has a test.** The nixosTest `server` proves that a password never logs in and that a closed port stays closed. The check `module-deploy` builds a fixture node, asserts the rollback settings, and runs the checks of deploy-rs. It proves that a node with `check = false` stays out of those checks.

## Consequences

A repo takes the version of deploy-rs that tabkit pins.

Every service of a machine shares one kernel. A service that a kernel exploit breaks reaches every other service, and the backups off the machine are the only part out of reach.

The installer of the host and the layout of its disks stay in the repo, because they name its hardware.

## Rules

- A machine that a repo runs imports `nixosModules.server`.
- A machine runs its services on the host. tabkit has no guest module.
- A secret of a service is a path at run time outside the Nix store, and the module asserts it.
- `flakeModules.full-tier` runs the host in QEMU on two disks. A start refuses to run without its free memory and disk.
- A full tier command acts only on the QEMU process of its own state folder.
- A repo deploys a machine through `flakeModules.deploy`, with magic rollback on. `(CI: ci)`
- The first deploy after an install deploys the installed config again, so that a rollback has a generation of deploy-rs to return to.
- A release upgrade of NixOS is `deploy --boot` and a reboot, never a live switch.
- The nixosTest `server` and the check `module-deploy` run in CI. `(CI: ci)`
