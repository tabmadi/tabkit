# Prism, the API mock of a platform project's inner loop, per its ADR-0600. It is built from the npm tarball with a
# lockfile that lives here, so the project that runs it holds no `package.json` and no `node_modules`.
{ pkgs }:
pkgs.buildNpmPackage rec {
  pname = "prism";
  version = "5.15.10";
  src = pkgs.fetchurl {
    url = "https://registry.npmjs.org/@stoplight/prism-cli/-/prism-cli-${version}.tgz";
    hash = "sha256-KA4//E/9n+I8LL35ESIf4bXHRUhnRhkdfKckJIrJrAg=";
  };
  sourceRoot = "package";
  postPatch = "cp ${./package-lock.json} package-lock.json";
  npmDepsHash = "sha256-CctZNtBxoRS3e1Yk4kwGUuo4bCwP51NFN64HtO0im+Y=";
  npmFlags = [ "--ignore-scripts" ];
  # The tarball holds the built `dist/`.
  dontNpmBuild = true;
  meta = {
    description = "OpenAPI mock server";
    license = pkgs.lib.licenses.asl20;
    mainProgram = "prism";
  };
}
