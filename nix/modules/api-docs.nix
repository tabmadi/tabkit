# `tabkit-api-docs` shows an OpenAPI document in a local Scalar page, per ADR-1500. It is a lazy tool like every other,
# so nobody fetches Scalar before the first call. The page is outside every app: no bundle, no route, and no login.
{ pkgs }:
let
  # Scalar's standalone build, pinned by version and hash. MIT.
  scalar = pkgs.fetchurl {
    url = "https://cdn.jsdelivr.net/npm/@scalar/api-reference@1.89.0/dist/browser/standalone.js";
    hash = "sha256-Ai3OecS0N3GsPMHi4ljGxiZ+q2g6qgA2npo1iqe6Hs0=";
  };

  # The AI agent of Scalar is on by default on localhost, and it uploads the document on the first message. So it is
  # off, and so are the links that open the document in an AI tool. The policy lets the page reach only its own
  # server, so no setting that Scalar adds later can send the document anywhere.
  page = pkgs.writeText "index.html" ''
    <!doctype html>
    <html lang="en">
      <head>
        <meta charset="utf-8">
        <meta http-equiv="Content-Security-Policy" content="default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self'">
        <title>API reference</title>
      </head>
      <body>
        <div id="app"></div>
        <script src="./standalone.js"></script>
        <script src="./config.js"></script>
      </body>
    </html>
  '';
  config = pkgs.writeText "config.js" ''
    Scalar.createApiReference("#app", {
      url: "./openapi.json",
      agent: { disabled: true },
      hideOpenInAiLinks: true,
      telemetry: false,
    });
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
    cp ${scalar} "$dir/standalone.js"
    cp ${page} "$dir/index.html"
    cp ${config} "$dir/config.js"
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
