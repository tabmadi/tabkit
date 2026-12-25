# ADR-0000: Foundations

- **Status:** Accepted
- **Related:** [ADR-0100](0100-toolchain.md), [ADR-1500](1500-module.md), [ADR-1600](1600-nixos-modules.md), [ADR-2200](2200-architecture.md)
- **Decides:** tabkit is one tagged flake for the checks, the generators, and the Nix toolchain, and every decision is an ADR.

## Context

A group of repos with one toolchain shape needs the same Nix code in each repo: the dprint wrapper, the check helper, the git hooks, and the shared checks. Copied code drifts, and a fix in one copy never reaches the others.

## Decision

tabkit holds the Rust binary of checks and generators, per [ADR-2200](2200-architecture.md), and the Nix code that every repo shares, per [ADR-1500](1500-module.md). One tag ships both, so a change to a rule and to a module reaches a repo through one pin. It also ships opt-in NixOS modules for the machines that a repo runs, per [ADR-1600](1600-nixos-modules.md). A repo imports it and adds only its language tools. The docs and the configs stay in each repo, because a reader needs them in place.

**It is opinionated.** A default is a decision. The code is public under the Apache License 2.0. It has one maintainer and makes no promise of support or compatibility.

**Every version is 0.y.z with a plain tag.** A new or stricter shared check bumps the minor version, and a fix bumps the patch version. A repo pins a tag in its flake input, and its gate decides when to move.

**The recipe names are a contract.** The recipes `setup`, `format`, `lint`, `test`, `check`, and `ci` always exist, per [ADR-0100](0100-toolchain.md). Their names do not change.

**Every decision is an ADR.** An ADR states a rule as true now. A gap between an ADR and the code is a defect in the code.

**An ADR has a fixed shape.** It has a `Status`, a one-sentence `Decides` line, and the sections `Context`, `Decision`, `Consequences`, and `Rules`. The `Rules` section is a flat list, so a grep over all ADRs finds every convention.

**Inside this repo, an ADR links only to other ADRs.** A README or a guide moves, and the ADR outlives it. A link to a published standard is allowed.

## Consequences

One fix to a shared check reaches every repo when it moves its input to the new tag.

A release can fail a repo's gate. The repo then keeps its tag until it fixes the findings.

## Rules

- Every ADR has a `Status`, a one-sentence `Decides` line, and a flat `Rules` section. `(CI: lint-prose)`
- Inside this repo, an ADR links only to other ADRs.
- The recipes `setup`, `format`, `lint`, `test`, `check`, and `ci` exist, and their names do not change.
- Every version is `0.y.z`, and a tag is `v0.y.z` with no suffix.
- A new or stricter shared check bumps the minor version.
