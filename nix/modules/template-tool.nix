# `tabkit-template` pins the template that a repo came from, and lists or copies the files that the repo shares with it.
# The template is the input `template` of flake.nix, which is not a flake. Its `template/shared.txt` lists the shared files.
# A project lists the shared files that it changed on purpose in `.config/template-keep.txt`, and drift and sync skip them.
# A project whose CI runner is offline sets TABKIT_CACHE_URL. Then `seed` pushes every locked input that the cache lacks,
# so the runner finds a new pin there, and `pin` seeds after it pins. `seed --check` only lists them and fails.
# TABKIT_CACHE_TOKEN_FILE holds the push token, and TABKIT_CACHE_CA_FILE the cache CA.
{ pkgs }:
pkgs.writeShellApplication {
  name = "tabkit-template";
  runtimeInputs = [
    pkgs.gnugrep
    pkgs.jq
    pkgs.diffutils
    pkgs.coreutils
    pkgs.niks3
    pkgs.curl
  ];
  text = ''
    usage() {
      echo "Use: tabkit-template pin <rev> | seed [--check] | drift [--source <path>] | sync | source-url" >&2
      exit 2
    }
    lock=flake.lock
    has_input() {
      if ! jq -e '.nodes.template' "$lock" >/dev/null 2>&1; then
        echo "flake.lock has no input named template. Add it to flake.nix and run nix flake lock." >&2
        exit 1
      fi
    }
    origin() {
      jq -r '.nodes.template.original | if .type == "github" then "github:\(.owner)/\(.repo)" else error("the input template is not on GitHub") end' "$lock"
    }
    # The pinned template in the Nix store. Nix fetches it once and reads the store copy after that.
    pinned() {
      nix eval --raw --impure --expr \
        "(builtins.fetchTree (builtins.fromJSON (builtins.readFile ./$lock)).nodes.template.locked).outPath"
    }
    # Each locked input of the flake in the Nix store, one path on each line. The flake's own source is not an input.
    input_paths() {
      nix flake archive --json | jq -r '[.inputs | .. | objects | select(has("path")) | .path] | unique | .[]'
    }
    # Pushes each locked input that the cache at TABKIT_CACHE_URL lacks. With `check`, lists them and fails instead.
    seed() {
      local cache=''${TABKIT_CACHE_URL:-} mode=$1 path hash code
      local -a missing=() ca=()
      if [ -z "$cache" ]; then
        echo "TABKIT_CACHE_URL is not set, so no cache is seeded."
        return 0
      fi
      if [ -n "''${TABKIT_CACHE_CA_FILE:-}" ]; then
        ca=(--cacert "$TABKIT_CACHE_CA_FILE")
        export SSL_CERT_FILE=$TABKIT_CACHE_CA_FILE
      fi
      while IFS= read -r path; do
        hash=''${path#/nix/store/}
        hash=''${hash%%-*}
        code=$(curl -s -o /dev/null -w '%{http_code}' "''${ca[@]}" "$cache/$hash.narinfo" || true)
        if [ "$code" != 200 ]; then
          missing+=("$path")
        fi
      done < <(input_paths)
      if [ ''${#missing[@]} -eq 0 ]; then
        echo "The cache at $cache holds every locked input."
        return 0
      fi
      if [ "$mode" = check ]; then
        for path in "''${missing[@]}"; do
          echo "$path is not in the cache at $cache" >&2
        done
        echo "Push them before CI runs: run tabkit-template seed with the push token." >&2
        return 1
      fi
      local token=''${TABKIT_CACHE_TOKEN_FILE:-}
      if [ -z "$token" ] || [ ! -r "$token" ]; then
        echo "TABKIT_CACHE_TOKEN_FILE names no readable token, so ''${#missing[@]} input(s) are not pushed to $cache." >&2
        return 1
      fi
      niks3 push --server-url "$cache" --auth-token-path "$token" "''${missing[@]}"
      echo "Pushed ''${#missing[@]} locked input(s) to $cache, so an offline runner finds them."
    }
    # Prints each shared path that differs from the template at $1, and returns 1 when there is one.
    # A path in .config/template-keep.txt belongs to the project, so it is never compared.
    differing() {
      local src=$1 list status=0 keep=""
      list="$src/template/shared.txt"
      if [ -f .config/template-keep.txt ]; then
        keep=$(grep -v -e '^#' -e '^$' .config/template-keep.txt || true)
      fi
      if [ ! -f "$list" ]; then
        echo "The pinned template has no template/shared.txt." >&2
        exit 1
      fi
      while IFS= read -r path; do
        case "$path" in
        "" | "#"*) continue ;;
        esac
        if grep -qxF -- "$path" <<<"$keep"; then
          continue
        fi
        if [ ! -f "$path" ] || ! cmp -s "$src/$path" "$path"; then
          echo "$path"
          status=1
        fi
      done <"$list"
      return "$status"
    }

    case "''${1:-}" in
    seed)
      case "''${2:-}" in
      "") seed push ;;
      --check) seed check ;;
      *) usage ;;
      esac
      ;;
    pin)
      [ $# -eq 2 ] || usage
      has_input
      prefetch=$(nix flake prefetch --json "$(origin)/$2")
      locked=$(jq -c '.locked + { narHash: .hash }' <<<"$prefetch")
      tmp=$(mktemp)
      jq --argjson locked "$locked" '.nodes.template.locked = $locked' "$lock" >"$tmp"
      mv "$tmp" "$lock"
      echo "Pinned the template at $(jq -r .rev <<<"$locked")."
      seed push
      ;;
    drift)
      if [ "''${2:-}" = "--source" ] && [ $# -eq 3 ]; then
        src=$3
      elif [ $# -eq 1 ]; then
        has_input
        src=$(pinned)
      else
        usage
      fi
      if ! paths=$(differing "$src"); then
        while IFS= read -r path; do
          echo "$path: differs from the pinned template" >&2
        done <<<"$paths"
        echo "Run just template-sync to copy the pinned version of each file." >&2
        exit 1
      fi
      ;;
    sync)
      [ $# -eq 1 ] || usage
      has_input
      src=$(pinned)
      paths=$(differing "$src" || true)
      while IFS= read -r path; do
        [ -n "$path" ] || continue
        install -D -m 644 "$src/$path" "$path"
        echo "copied $path"
      done <<<"$paths"
      ;;
    source-url)
      [ $# -eq 1 ] || usage
      has_input
      jq -r '.nodes.template.original | "https://github.com/\(.owner)/\(.repo).git"' "$lock"
      ;;
    *) usage ;;
    esac
  '';
}
