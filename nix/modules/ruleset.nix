# `tabkit-ruleset` makes the ruleset of the default branch on GitHub match .github/ruleset.json, so branch protection is
# configuration in the repository. It updates the ruleset with the same name, or creates it. It also sets the merge
# settings of the repository: squash only, with the pull request title as the commit and no body. With --dry-run it
# prints the calls and changes nothing.
{ pkgs }:
pkgs.writeShellApplication {
  name = "tabkit-ruleset";
  runtimeInputs = [
    pkgs.gh
    pkgs.jq
  ];
  text = ''
    dry=false
    case "''${1:-}" in
    "") ;;
    --dry-run) dry=true ;;
    *)
      echo "Use: tabkit-ruleset [--dry-run]" >&2
      exit 2
      ;;
    esac
    file=.github/ruleset.json
    [ -f "$file" ] || {
      echo "✗ $file is missing" >&2
      exit 1
    }
    name=$(jq -er .name "$file")
    repo=$(gh repo view --json nameWithOwner --jq .nameWithOwner)
    id=$(gh api "repos/$repo/rulesets" --jq ".[] | select(.name == \"$name\") | .id")
    if [ -n "$id" ]; then
      set -- --method PUT "repos/$repo/rulesets/$id"
    else
      set -- --method POST "repos/$repo/rulesets"
    fi
    echo "→ gh api $* --input $file"
    [ "$dry" = true ] || gh api "$@" --input "$file" >/dev/null
    echo "✓ the ruleset $name of $repo matches $file"
    set -- --method PATCH "repos/$repo" -f squash_merge_commit_title=PR_TITLE -f squash_merge_commit_message=BLANK \
      -F allow_squash_merge=true -F allow_merge_commit=false -F allow_rebase_merge=false
    echo "→ gh api $*"
    [ "$dry" = true ] || gh api "$@" >/dev/null
    echo "✓ $repo merges by squash, with the pull request title as the commit"
  '';
}
