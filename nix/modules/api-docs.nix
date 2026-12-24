# `tabkit-api-docs` shows an OpenAPI document in a local RapiDoc page, per ADR-1500. It is a lazy tool like every other,
# so nobody fetches RapiDoc before the first call. The page is outside every app: no bundle, no route, and no login.
{ pkgs }:
let
  # RapiDoc's one file, pinned by version and hash. MIT, with no dependencies. The same viewer as a project's public page.
  rapidoc = pkgs.fetchurl {
    url = "https://cdn.jsdelivr.net/npm/rapidoc@15.3.0/dist/rapidoc-min.js";
    hash = "sha256-iDuBphalyzLLWSVFBQwo1ireDGemDf315vZ7sJmaAQg=";
  };

  # Read-only, like the public page: no request console and no search. The policy lets the page reach only its own
  # server, so the document stays on the machine.
  page = pkgs.writeText "index.html" ''
    <!doctype html>
    <html lang="en">
      <head>
        <meta charset="utf-8">
        <meta http-equiv="Content-Security-Policy" content="default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self'">
        <title>API reference</title>
        <script type="module" src="./rapidoc-min.js"></script>
      </head>
      <body>
        <rapi-doc spec-url="./openapi.json" render-style="read" show-header="false" allow-try="false" allow-search="false"
          allow-advanced-search="false" allow-authentication="false" allow-server-selection="false"></rapi-doc>
      </body>
    </html>
  '';
in
pkgs.writeShellApplication {
  name = "tabkit-api-docs";
  runtimeInputs = [
    pkgs.curl
    pkgs.darkhttpd
  ];
  text = ''
    if [ $# -ne 1 ]; then
      echo "Use: tabkit-api-docs <file or URL of an OpenAPI document>" >&2
      echo "A URL gets Authorization: Bearer \$API_CREDENTIAL when that variable is set." >&2
      exit 2
    fi
    dir=$(mktemp -d)
    case "$1" in
      http://* | https://*)
        auth=()
        if [ -n "''${API_CREDENTIAL:-}" ]; then
          auth=(-H "Authorization: Bearer $API_CREDENTIAL")
        fi
        curl -fsS "''${auth[@]}" "$1" -o "$dir/openapi.json"
        ;;
      *) cp "$1" "$dir/openapi.json" ;;
    esac
    cp ${rapidoc} "$dir/rapidoc-min.js"
    cp ${page} "$dir/index.html"
    port=''${API_DOCS_PORT:-7070}
    url="http://127.0.0.1:$port/"
    darkhttpd "$dir" --addr 127.0.0.1 --port "$port" --no-listing > /dev/null &
    server=$!
    # The server stops with the command, and the copy of the document goes with it.
    trap 'kill "$server" 2> /dev/null; rm -rf "$dir"' EXIT INT TERM
    echo "API reference at $url. Stop it with Ctrl+C."
    # A browser opens only for a person at a terminal, never for a script.
    if [ -t 1 ]; then
      if command -v xdg-open > /dev/null; then
        xdg-open "$url" > /dev/null 2>&1 || true
      elif command -v open > /dev/null; then
        open "$url" || true
      fi
    fi
    wait "$server"
  '';
}
