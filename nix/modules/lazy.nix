# Lazy tools: every tool of the dev shell is a stub that fetches its pinned package on first use, per ADR-1500.
# A stub knows the exact store path from flake.lock, with no build dependency on it. So entering the shell
# fetches no tool, and a tool that nobody calls is never fetched.
{ pkgs, lib }:
let
  # The roots of a repo live in its `.tabkit/`, found by walking up to the folder that holds `.git`. git itself is a
  # lazy tool, so the walk does not call it. Outside a repo, the roots live in the cache of the user.
  findRoot = pkgs.writeShellScript "tabkit-root" ''
    dir=$PWD
    while [ "$dir" != / ] && [ ! -e "$dir/.git" ]; do
      dir=''${dir%/*}
      dir=''${dir:-/}
    done
    if [ -e "$dir/.git" ]; then
      echo "$dir/.tabkit"
    else
      echo "''${XDG_CACHE_HOME:-$HOME/.cache}/tabkit"
    fi
  '';

  # The first use of a tool: build or substitute its pinned path, root it against garbage collection, and link
  # its programs into one directory on PATH. The roots live in the repo, so a new pin replaces the old one.
  fetch = pkgs.writeShellScript "tabkit-fetch" ''
    set -euo pipefail
    id=$1 drv=$2 output=$3 want=$4 label=$5
    root=$(${findRoot})
    mkdir -p "$root/tools" "$root/bin"
    # The nix of the machine, never a stub. A repo may list nix as a tool, and the stub of nix calls this fetch, so a
    # fetch through that stub calls itself without end.
    nix=
    IFS=: read -ra dirs <<< "$PATH"
    for dir in "''${dirs[@]}"; do
      case $dir in /nix/store/*-stub-*) continue ;; esac
      if [ -x "$dir/nix" ]; then
        nix=$dir/nix
        break
      fi
    done
    if [ -z "$nix" ]; then
      echo "tabkit: cannot fetch $label, $want: no nix of the machine is on PATH" >&2
      exit 127
    fi
    if [ ! -e "$want" ]; then
      echo "tabkit: fetching $label on first use" >&2
      log=$(mktemp)
      if ! { [ -e "$drv" ] && "$nix" build --quiet --out-link "$root/tools/$id" "$drv^$output" 2> "$log"; } &&
        ! "$nix" build --quiet --out-link "$root/tools/$id" "$want" 2>> "$log"; then
        echo "tabkit: cannot fetch $label, $want, from the substituters of this machine:" >&2
        tail -n 5 "$log" >&2
        rm -f "$log"
        exit 127
      fi
      rm -f "$log"
    elif [ ! -e "$root/tools/$id" ]; then
      "$nix" build --quiet --out-link "$root/tools/$id" "$want" 2>/dev/null || true
    fi
    if [ -d "$want/bin" ]; then
      for program in "$want"/bin/*; do
        ln -sfn "$program" "$root/bin/''${program##*/}"
      done
    fi
  '';

  # The programs of a package that a stub stands for. A package names its main program, and these packages also
  # ship programs that a recipe or a tool calls by name. Every other program appears on PATH after the first fetch.
  extraPrograms = {
    age = [ "age-keygen" ];
    bun = [ "bunx" ];
    go = [ "gofmt" ];
    gnupg = [
      "gpg-agent"
      "gpgconf"
    ];
    nodejs = [
      "npm"
      "npx"
      "corepack"
    ];
    postgresql = [
      "initdb"
      "pg_ctl"
      "pg_dump"
      "pg_isready"
      "pg_restore"
      "postgres"
      "psql"
      "createdb"
    ];
    prometheus = [ "promtool" ];
    # `cargo test` runs rustdoc for the doc tests, which ships beside rustc. Without it a rustdoc elsewhere on PATH runs.
    rustc = [ "rustdoc" ];
    # `cargo fmt` runs cargo-fmt, which ships beside rustfmt.
    rustfmt = [ "cargo-fmt" ];
    openssh = [
      "scp"
      "ssh-keygen"
    ];
  };

  programs =
    extra: drv:
    let
      name = lib.getName drv;
    in
    lib.unique (
      [ (drv.meta.mainProgram or name) ] ++ (extraPrograms.${name} or [ ]) ++ (extra.${name} or [ ])
    );

  # The facts that a stub needs, with no dependency on the package.
  pin =
    drv:
    let
      out = lib.getBin drv;
      want = builtins.unsafeDiscardStringContext out.outPath;
    in
    {
      inherit want;
      id = baseNameOf want;
      drv = builtins.unsafeDiscardStringContext out.drvPath;
      output = out.outputName or "out";
    };

  # A package of stubs, one per program.
  stub =
    extra: drv:
    let
      p = pin drv;
      write = program: ''
        cat > "$out/bin/${program}" <<'EOF'
        #!${pkgs.runtimeShell}
        [ -e ${p.want} ] || ${fetch} ${p.id} ${p.drv} ${p.output} ${p.want} ${program} || exit 127
        exec ${p.want}/bin/${program} "$@"
        EOF
        chmod +x "$out/bin/${program}"
      '';
    in
    pkgs.runCommand "stub-${p.id}" { } (
      "mkdir -p $out/bin\n" + lib.concatMapStrings write (programs extra drv)
    );
in
{
  inherit stub pin;

  # Every real package, for a fetch of all of them at once: an air-gapped bundle, a CI runner, or a person offline.
  all =
    packages:
    pkgs.linkFarm "tabkit-tools" (
      map (drv: {
        name = (pin drv).id;
        path = lib.getBin drv;
      }) packages
    );

  # `tabkit-tools fetch` fetches every tool now. `tabkit-tools prune` drops the roots of tools that the pin no longer
  # names, so the store can collect them. The shell runs `prune` on entry.
  command =
    packages:
    let
      lines = lib.concatMapStrings (
        drv:
        let
          p = pin drv;
        in
        "${p.id} ${p.drv} ${p.output} ${p.want}\n"
      ) packages;
      list = builtins.toFile "tabkit-tools.txt" lines;
    in
    pkgs.writeShellScriptBin "tabkit-tools" ''
      set -euo pipefail
      root=$(${findRoot})
      case "''${1:-}" in
        fetch)
          while read -r id drv output want; do
            ${fetch} "$id" "$drv" "$output" "$want" "$id"
          done < ${list}
          echo "✓ every tool is here"
          ;;
        prune)
          mkdir -p "$root/tools" "$root/bin"
          for link in "$root"/tools/*; do
            [ -e "$link" ] || [ -L "$link" ] || continue
            grep -q "^''${link##*/} " ${list} || rm -f "$link"
          done
          for link in "$root"/bin/*; do
            [ -L "$link" ] || continue
            target=$(readlink "$link")
            grep -q " ''${target%/bin/*}$" ${list} || rm -f "$link"
          done
          echo "$root/bin"
          ;;
        *)
          echo "Use: tabkit-tools fetch | prune" >&2
          exit 2
          ;;
      esac
    '';
}
