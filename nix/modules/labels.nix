# `tabkit-labels` makes the labels of the forge match .github/labels.yml and .github/labels.extra.yml.
# A label in a file is created, or given the color and description of the file.
# With --prune, a label in neither file is deleted, so the committed set is the whole set.
# With --forge forgejo, it writes the labels of the organization that owns FORGE_REPO through FORGE_URL and FORGE_TOKEN.
# A label with `exclusive: true` is exclusive on Forgejo, so an issue holds one label of its scope. GitHub ignores the key.
{ pkgs }:
pkgs.writeShellApplication {
  name = "tabkit-labels";
  runtimeInputs = [
    pkgs.gh
    pkgs.yq-go
    pkgs.jq
    pkgs.curl
  ];
  text = ''
    prune=false
    dry=false
    forge=github
    usage() {
      echo "Use: tabkit-labels [--prune] [--dry-run] [--forge github|forgejo]" >&2
      exit 2
    }
    while [ $# -gt 0 ]; do
      case $1 in
      --prune) prune=true ;;
      --dry-run) dry=true ;;
      --forge)
        [ $# -ge 2 ] || usage
        forge=$2
        shift
        ;;
      *) usage ;;
      esac
      shift
    done
    case $forge in
    github | forgejo) ;;
    *) usage ;;
    esac
    files=(.github/labels.yml)
    [ -f .github/labels.extra.yml ] && files+=(.github/labels.extra.yml)
    # shellcheck disable=SC2016 # $item is a variable of yq, not of the shell.
    want=$(yq ea -o=json '. as $item ireduce ([]; . + $item)' "''${files[@]}")
    run() {
      echo "$*"
      if [ "$dry" = false ]; then "$@" >/dev/null; fi
    }

    if [ "$forge" = forgejo ]; then
      for name in FORGE_URL FORGE_REPO FORGE_TOKEN; do
        if [ -z "''${!name:-}" ]; then
          echo "tabkit-labels: $name is unset. The forgejo mode needs FORGE_URL, FORGE_REPO, and FORGE_TOKEN" >&2
          exit 1
        fi
      done
      api="''${FORGE_URL%/}/api/v1/orgs/''${FORGE_REPO%%/*}/labels"
      # The token goes to curl on standard input, so it never shows in the process list.
      forgejo() {
        printf 'header = "Authorization: token %s"\nheader = "Content-Type: application/json"\n' "$FORGE_TOKEN" |
          curl -fsS --config - "$@"
      }
      # The forge returns the labels in pages, and it can lower the page size, so this reads until a page is empty.
      have='[]'
      for ((page = 1; ; page++)); do
        part=$(forgejo "$api?limit=50&page=$page")
        [ "$(jq length <<<"$part")" -eq 0 ] && break
        have=$(jq -c --argjson part "$part" '. + $part' <<<"$have")
      done
      while IFS= read -r label; do
        name=$(jq -r .name <<<"$label")
        body=$(jq -c '{name, color, description: (.description // ""), exclusive: (.exclusive // false)}' <<<"$label")
        id=$(jq -r --arg n "$name" 'map(select(.name == $n)) | first | .id // empty' <<<"$have")
        if [ -n "$id" ]; then
          run forgejo -X PATCH --data "$body" "$api/$id"
        else
          run forgejo -X POST --data "$body" "$api"
        fi
      done < <(jq -c '.[]' <<<"$want")
      if [ "$prune" = true ]; then
        jq -r --argjson want "$want" '.[] | select(.name as $n | ($want | map(.name) | index($n)) == null) | .id' <<<"$have" |
          while IFS= read -r id; do run forgejo -X DELETE "$api/$id"; done
      fi
      exit 0
    fi

    have=$(gh label list --limit 1000 --json name --jq '[.[].name]')
    while IFS= read -r label; do
      name=$(jq -r .name <<<"$label")
      color=$(jq -r .color <<<"$label")
      description=$(jq -r '.description // ""' <<<"$label")
      if jq -e --arg n "$name" 'index($n) != null' <<<"$have" >/dev/null; then
        run gh label edit "$name" --color "$color" --description "$description"
      else
        run gh label create "$name" --color "$color" --description "$description"
      fi
    done < <(jq -c '.[]' <<<"$want")
    if [ "$prune" = true ]; then
      jq -r --argjson want "$want" '.[] | select(. as $n | ($want | map(.name) | index($n)) == null)' <<<"$have" |
        while IFS= read -r name; do run gh label delete "$name" --yes; done
    fi
  '';
}
