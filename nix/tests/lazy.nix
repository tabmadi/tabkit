# The check of the lazy tools of ADR-1500. A repo may list nix itself as a tool. Then the fetch of a tool must call the
# nix of the machine, not the stub of nix, and a fetch that fails must end at once and name the missing path.
{ pkgs }:
let
  lazy = import ../modules/lazy.nix {
    inherit pkgs;
    inherit (pkgs) lib;
  };
  # A package whose program is nix. The stub has no dependency on it, so its path is absent in the build.
  tool = pkgs.writeShellScriptBin "nix" "exit 0";
  stub = lazy.stub { } tool;
  inherit (lazy.pin tool) want;
  # The nix of the machine on a closed site without the path: it records each call and fails.
  machine = pkgs.writeShellScriptBin "nix" ''
    echo "$*" >> "$CALLS"
    echo "error: path ''${@: -1} is not valid" >&2
    exit 1
  '';
in
pkgs.runCommand "module-lazy" { } ''
  export HOME=$TMPDIR XDG_CACHE_HOME=$TMPDIR/cache CALLS=$TMPDIR/calls
  cd "$TMPDIR"
  export PATH=${stub}/bin:${machine}/bin:${pkgs.coreutils}/bin:${pkgs.gnugrep}/bin
  rc=0
  timeout 30 nix --version 2> err || rc=$?
  cat err
  [ "$rc" = 127 ] || { echo "the stub exited $rc, not 127"; exit 1; }
  grep -q "cannot fetch nix, ${want}" err
  grep -q "is not valid" err
  [ "$(wc -l < calls)" = 1 ] || { echo "the nix of the machine ran $(wc -l < calls) times, not once"; exit 1; }
  touch $out
''
