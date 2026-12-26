# Platform layout

`tabkit-ops` reads a project through these paths, per [ADR-1200](../adr/1200-platform-commands.md). A project that moves one of them breaks the commands that read it.

| Path | Holds | Read by |
| --- | --- | --- |
| `infra/helm/platform/<chart>/` | The platform charts | `gen-image-allowlist`, `cluster`, `platform-deploy`, `native` |
| `infra/helm/service/` | The chart of every service | `gen-image-allowlist`, `service-deploy`, `native` |
| `infra/gitops/platform/shared-values.yaml` | The values of every environment | `gen-image-allowlist` |
| `infra/gitops/platform/<env>/values.yaml` | The platform values of one environment | `gen-image-allowlist`, `promote-dev-staging`, `promote-prod` |
| `infra/gitops/services/<env>/values/<service>.yaml` | The image pins of one service | `promote-dev-staging`, `promote-prod`, `ci-prune-registry` |
| `infra/gitops/platform/image-allowlist.yaml` | The generated allow-list | `gen-image-allowlist` |
| `infra/local/image-refs.txt` | The generated warm list | `gen-image-allowlist`, `cluster` |
| `infra/gitops/local-bootstrap/appset-platform.yaml`, `infra/gitops/services/local/` | The value files of the local cluster | `native` |
| `infra/gateway/` | The edge's `Middleware` and `IngressRoute` objects | `native` |
| `test/e2e/lighthouse/images.yaml` | The containers of the Lighthouse stack | `gen-image-allowlist` |
| `infra/auth/cosign/signing-key.enc.yaml` | The encrypted signing key. A runner that holds the key as a file sets `COSIGN_KEY_FILE` and `COSIGN_PASSWORD` instead | `ci-sign` |
| `scripts/lib/ports.sh` | The registry of local ports | `native` |
| `scripts/identity-seed.sh` | The project's own seed of the cluster | `cluster` |
| `test/e2e/fixtures/identities.ts` | The committed test identities | `native` |
| `services/<service>/.env.example` | The database of each service | `native` |
