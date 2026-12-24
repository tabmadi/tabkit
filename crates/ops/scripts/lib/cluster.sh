# shellcheck shell=bash
# The cluster helpers for the shell scripts that a project keeps for itself. The commands of tabkit-ops are Rust.

# shellcheck disable=SC2317  # the guard's `return` is reached when re-sourced.
if [[ -n "${__CLUSTER_SH_LOADED:-}" ]]; then return 0 2>/dev/null || true; fi
__CLUSTER_SH_LOADED=1

source "$(dirname "${BASH_SOURCE[0]}")/bootstrap.sh"

# kind reads the proxy variables from its own environment, and only kind can add the node's name to NO_PROXY.
# The egress of this machine comes from tabkit-ops, per ADR-1300.
eval "$(tabkit-ops egress env)"
CLUSTER="${CLUSTER:-platform}"
# shellcheck disable=SC2034  # the project scripts that source this file read these three.
NS="${NS:-platform}"
# shellcheck disable=SC2034
DOMAIN="${DOMAIN:-dev.localtest.me}"
# shellcheck disable=SC2034
ZOT_IMAGE="ghcr.io/project-zot/zot-linux-amd64:v2.1.23"

# The one local cluster, per ADR-0600 of a platform project. `CLUSTER` names another, such as a CI preview.
up_hint() { printf 'just cluster-up'; }
cluster_name() { printf '%s' "$CLUSTER"; }
cluster_exists() { kind get clusters 2>/dev/null | grep -qx "$1"; }
cluster_ctx() { printf 'kind-%s' "$CLUSTER"; }

k() { kubectl --context "$(cluster_ctx)" "$@"; }
h() { helm --kube-context "$(cluster_ctx)" "$@"; }

# Poll until a command succeeds, so every script waits the same way.
wait_for() { # <what> <seconds> <cmd> [args]
  local what="$1" budget="$2"
  shift 2
  local waited=0
  until "$@" >/dev/null 2>&1; do
    [ "$waited" -ge "$budget" ] && fail "timed out after ${budget}s waiting for ${what}"
    sleep 2
    waited=$((waited + 2))
  done
}

# `build` is the offline path and needs the dependency's repo registered in the caller's helm config.
# `update` resolves it from Chart.yaml. Developer machines pass on the first, and clean runners only on the second.
chart_deps() { helm dependency build "$1" >/dev/null 2>&1 || helm dependency update "$1" >/dev/null; }

# An absent tool looks like an answer: a failed `kind get clusters` looks like a cluster that was never created.
# Every probe below has the same problem. So check the tools first, and `not found` cannot mean `not created`.
require_tools() {
  local tool
  for tool in "$@"; do
    command -v "$tool" >/dev/null 2>&1 ||
      fail "${tool} not found on PATH. Run this through just, inside the dev shell of flake.nix, which puts the pinned toolchain there"
  done
}

# Fail unless the probe can run. Otherwise an unreachable cluster looks like `not deployed` to every idempotence guard.
require_cluster() {
  require_tools kubectl
  k cluster-info >/dev/null 2>&1 ||
    fail "cluster $(cluster_ctx) is not reachable. Run '$(up_hint)' first"
}

# The committed ApplicationSet named apps after the values file, and now it removes the extension. So both names exist.
# A wrong guess leaves auto-sync on, and Argo reverts the deploy.
argo_service_app() {
  local name
  for name in "local-service-${1}" "local-service-${1}.yaml"; do
    if k -n argocd get application.argoproj.io "$name" >/dev/null 2>&1; then
      echo "$name"
      return 0
    fi
  done
}
