# The push to the binary cache of ADR-2300. It runs after `just ci` in a CI job, and pushes only the paths that the job
# built itself: a path from a public cache is never pushed again. Without a cache URL or an OIDC token it does nothing,
# so a fork, a pull request, and a project without a cache stay unchanged.
{ pkgs }:
pkgs.writeShellApplication {
  name = "nix-cache-push";
  runtimeInputs = [
    pkgs.nix
    pkgs.jq
    pkgs.curl
    pkgs.coreutils
    pkgs.findutils
    pkgs.gnugrep
    pkgs.gnused
    pkgs.niks3
  ];
  text = ''
    url="''${NIX_CACHE_URL:-}"
    if [ -z "$url" ]; then
      echo "NIX_CACHE_URL is not set, so nothing is pushed."
      exit 0
    fi
    if [ -z "''${ACTIONS_ID_TOKEN_REQUEST_URL:-}" ] || [ -z "''${ACTIONS_ID_TOKEN_REQUEST_TOKEN:-}" ]; then
      echo "This job has no OIDC token, so nothing is pushed. A push needs 'id-token: write' on the job."
      exit 0
    fi

    if ! curl -sf --max-time 10 "$url/nix-cache-info" > /dev/null; then
      echo "::error::The binary cache at $url does not answer, so nothing is pushed."
      exit 1
    fi

    # Every dev shell of the flake, so a later job finds each one in the cache.
    system="$(nix eval --raw --impure --expr builtins.currentSystem)"
    for shell in $(nix eval --json ".#devShells.$system" --apply builtins.attrNames | jq -r '.[]'); do
      nix build --no-link ".#devShells.$system.$shell"
    done
    # The shell holds only stubs, so the tools themselves go too, and a later job fetches each one from the cache.
    nix build --no-link ".#packages.$system.tabkit-tools"

    # The OIDC token of GitHub Actions, with the cache as its audience. niks3 asks again before the token expires.
    token_script="$(mktemp)"
    trap 'rm -f "$token_script" "$token_script".*' EXIT
    cat > "$token_script" <<EOF
    #!/usr/bin/env bash
    set -euo pipefail
    token=\$(curl -sSf -H "Authorization: bearer \$ACTIONS_ID_TOKEN_REQUEST_TOKEN" \
      "\$ACTIONS_ID_TOKEN_REQUEST_URL&audience=$url" | jq -r .value)
    jq -n --arg token "\$token" --arg expires "\$(date -u -d '+4 minutes' +%Y-%m-%dT%H:%M:%SZ)" \
      '{token: \$token, expires_at: \$expires}'
    EOF
    chmod +x "$token_script"

    # A path that this job built is ultimate. A path that came from a cache is not.
    nix path-info --all --json \
      | jq -r 'to_entries[] | select(.value.ultimate == true) | .key | select(endswith(".drv") | not)' \
      > "$token_script.listed"
    # A garbage collection can remove a path after the job built it. Such a path has nothing to push, and the next job
    # builds it again. One such path would fail its whole upload batch.
    xargs -r nix-store --check-validity --print-invalid < "$token_script.listed" > "$token_script.gone"
    grep -vxF -f "$token_script.gone" "$token_script.listed" > "$token_script.paths" || true
    echo "Pushing $(wc -l < "$token_script.paths") paths that this job built to $url"
    # A failed upload fails the job, per ADR-2300.
    pushed=0
    timeout 600 niks3 push --server-url "$url" --auth-token-script "$token_script" --retry-timeout 30s --stdin \
      < "$token_script.paths" > "$token_script.json" || pushed=$?
    jq -r 'select(.status == "error") | "\(.path): \(.message)"' "$token_script.json" > "$token_script.errors" || true
    # A failed path that is still in the store is a real failure. The error text names every path of a failed batch.
    cut -d: -f1 "$token_script.errors" | xargs -r nix-store --check-validity --print-invalid > "$token_script.left"
    cat "$token_script.left" >> "$token_script.gone"
    grep -vF -f "$token_script.left" "$token_script.errors" > "$token_script.failed" || true
    if [ -s "$token_script.gone" ]; then
      sed 's/^/gone from the store: /' "$token_script.gone"
      echo "::warning::$(wc -l < "$token_script.gone") paths left the store before the push, so the next job builds them again."
    fi
    if [ -s "$token_script.failed" ]; then
      sed 's/^/push failed: /' "$token_script.failed"
      echo "::error::The binary cache refused $(wc -l < "$token_script.failed") paths."
      exit 1
    fi
    if [ "$pushed" -ne 0 ] && ! [ -s "$token_script.errors" ]; then
      echo "::error::The push to the binary cache failed with exit code $pushed."
      exit 1
    fi
  '';
}
