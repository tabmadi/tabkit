# The check of the template pin of ADR-1500. A copy that matches the pinned template passes, a changed copy fails,
# a file that the copy keeps on purpose is skipped, and a template, which holds template/shared.txt, has no drift check of itself.
{
  pkgs,
  inputs,
  module,
  template,
}:
let
  inherit (pkgs.stdenv.hostPlatform) system;

  flake =
    path: imports:
    inputs.flake-parts.lib.mkFlake
      {
        inputs = inputs // {
          self = {
            outPath = path;
            inherit inputs;
          };
          template = ./fixtures/template-source;
        };
      }
      (
        {
          systems = [ system ];
          imports = [ module ] ++ imports;
        }
        // pkgs.lib.optionalAttrs (imports != [ ]) {
          tabkit.template = {
            description = "A fixture";
            welcomeText = "The first steps";
          };
        }
      );

  copy = flake ./fixtures/template-copy [ ];
  drifted = flake ./fixtures/template-drifted [ ];
  kept = flake ./fixtures/template-kept [ ];
  source = flake ./fixtures/template-source [ template ];
in
pkgs.runCommand "module-template-drift"
  {
    refused = pkgs.testers.testBuildFailure drifted.checks.${system}.template-drift;
  }
  ''
    test -e ${copy.checks.${system}.template-drift}
    test -e ${kept.checks.${system}.template-drift}
    grep -q "shared.md: differs from the pinned template" $refused/testBuildFailure.log
    ${
      if source.checks.${system} ? template-drift then
        "echo 'a template has a drift check of itself' >&2; exit 1"
      else
        "true"
    }
    touch $out
  ''
