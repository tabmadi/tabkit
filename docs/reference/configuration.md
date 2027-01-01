# Configuration

tabkit reads `.config/tabkit.toml`. An empty or missing file runs every rule with its defaults. A key sets a path or turns a rule off:

```toml
exclude = ["vendor/**"]
disable = ["construct/status", "docs"]

[adr]
foreign = ["games"]
index-matches-decides = false

[docs]
genre-dirs = ["adr", "guide", "reference"]
root-files = ["README.md", "tool-register.md"]

[messages]
dir = "apps/frontend/src/messages"

[requirements]
tests = ["**/*.test.ts", "e2e/**/*.spec.ts"]
```

`registry` in the `[adr]` table names the ADR number register, by default `docs/reference/adr-numbers.md`. A repo without the file skips `adr/registry`.

A `[rules]` table sets the citation and the paths of one rule or one group. A finding prints the citation at its end:

```toml
[rules."workflow/thin"]
cite = "ADR-0101"
exempt = ["**/check.yml"]

[rules.image]
cite = "ADR-0111"
```

| Rule | Path keys |
| --- | --- |
| `docs/security-standing` | `path` |
| `workflow/thin` | `paths`, `exempt` |
| `image/floating-tag` | `paths`, `exempt` |
| `image/unpinned-action` | `paths` |
| `image/action-version` | `paths` |
| `image/digest-pin` | `paths`, `placeholder-tags` |
| `workflow/runner-label` | `runners`, `paths` |
| `docs/duplicate-paragraph` | `min-words` |
| `docs/research-date` | `paths`, `exempt` |
| `script/log-vocabulary` | `paths`, `exempt` |
| `frontend/logical-property` | `paths` |
| `frontend/contrast` | `theme` |
| `frontend/fixture` | `paths`, `seams`, `sdks` |
| `sql/pii-tag` | `paths` |
| `alert/runbook` | `paths`, `annotation` |
| `alert/description` | `paths`, `annotation` |
| `alert/severity` | `paths`, `allowed`, `watchdog` |
| `api/audience` | `specs`, `values` |
| `api/version-header` | `parameter` |
| `edge/api-wildcard` | `access-rules` |
| `naming/resource` | `roles-doc`, `environments`, `local-tier`, `inventory`, `sops`, `overlays` |
| `helm/dependency-fallback` | `paths` |
| `helm/app-version` | `paths` |
| `project/identity` | `footprints`, `init-script`, `project-file`, `inventory`, `apex`, `exempt` |
| `edge/auth-inline` | `values`, `required`, `source` |
| `edge/l7-routes` | `paths` |
| `edge/strip-headers` | `manifests`, `chart`, `forward-auth`, `strip` |
| `gitops/env-scope` | `root` |
| `gitops/parity` | `overlay`, `allowlist` |
| `service/ports` | `registry`, `reserved` |
| `service/contract` | `values-root`, `linter-config` |
| `service/databases` | `values`, `local-secret`, `network-policy`, `secret-docs` |
| `service/workspace-copies` | `dockerfile` |
| `go/call-args` | `paths`, `exempt` |
| `money/spec` | `specs`, `component` |
| `money/no-float` | `skip` |
| `money/typescript` | `skip` |
| `kube/resource-governance` | `governance`, `charts`, `service-chart`, `shared-values`, `default-namespace`, `namespaces`, `chart-set`, `service-set`, `cpu-limit-allow` |
| `adr/adoption-components` | `inventory`, `adoption`, `section` |
| `adr/deferral-register` | `register`, `adr-dir`, `exempt` |
| `adr/tool-register` | `register`, `adr-dir` |
| `docs/stack-table` | `readme` |
| `docs/principles` | `foundations`, `adr-dir` |
| `docs/headcount` | `paths`, `exempt` |
| `gen/rules-index` | `rules-path`, `baseline-path`, `adr-dir`, `rules-intro`, `rules-outro`, `baseline-intro`, `security-areas` |
| `gen/data-classes` | `output`, `retention`, `header`, `footer`, `migrations` |
| `gen/shared-components` | `source`, `specs` |
| `gen/zod` | `out-dir`, `specs`, `skip`, `header` |
| `gen/admin` | `out-dir`, `specs`, `skip`, `header` |
| `gen/build-path` | `doc`, `workflows`, `exempt` |
| `affected` | `global-files`, `global-prefixes`, `runtime-ignore`, `smoke`, `smoke-doc` |

`placeholder-tags` of `image/digest-pin` lists the tags of an image that no release has promoted. The default is the commit SHA of forty zeros. `runners` of `workflow/runner-label` lists the runner configs, by default `infra/runner/*.nix`. Without a runner config, the rule does nothing.

A generator writes nothing until its first key is set: `rules-path`, `output`, `source`, `out-dir`, `doc`, or `smoke-doc` of `affected`.

Each `[[rules.affected.smoke]]` row holds `paths`, `point`, and `test`. A changed file under one of the `paths` sets `smoke` in the manifest of `tabkit affected`, and `tabkit-ops ci-e2e-gate` then runs the smoke suite. A path that ends in `/` is a directory, and any other path is one file. `gen/smoke-paths` writes the rows as a table between the `<!-- smoke-paths:begin -->` and `<!-- smoke-paths:end -->` markers of `smoke-doc`, and fails when an owner `test` does not exist. So the doc and the selection cannot differ.

These rules run only when a `[rules]` table adopts them, for the rule or for its group: `image/floating-tag`, `script/log-vocabulary`, `docs/headcount`, `docs/stack-table`, `docs/principles`, `project/identity`, `service/node-scope`, `service/contract`, `helm/app-version`, `sql/pii-tag`, `api/audience`, `api/prefixes`, `api/version-header`, `go/call-args`, `go/activity-register`, `go/service-deps`, `go/authz-dual-write`, `money/spec`, `money/no-float`, `money/typescript`, and `kube/resource-governance`. Their input exists in most repositories.

`tabkit check --only money,go/call-args` runs only those rule IDs or groups. An opt-in rule still needs its `[rules]` table.

Five rules run only when `--only` names them or their group: `kube/resource-governance`, `go/service-deps`, `edge/strip-headers`, `helm/app-version`, and `project/identity`. They call a slow program, need vendored charts, or judge one moment of a repository.

A line opts out of every rule with `tabkit:allow`, in an HTML comment in Markdown or in a comment in code.
