# The container image is scratch with the release binary

Note: ADR 0023 superseded the 0444 copy of ADR 0012 that point 3 compares with. The container config is unchanged.

The image holds the static musl binary and nothing else. It runs as a fixed unprivileged user, reads its config from a mounted file, and stops cleanly on a container stop. `deploy/compose.example.yaml` is the supported way to run it.

1. **Base and binary.** `FROM scratch` with the static musl binary. The image is under 10 MB. CI builds the image from the binaries of the release job through the `prebuilt` stage (`BINARY=prebuilt`), so the image runs the exact bytes the release ships. A local `docker build -t tinyobserve .` compiles in a pinned Rust Alpine stage. The multi-arch image (amd64 and arm64) is pushed to GHCR as `X.Y.Z` and `latest` only by the publish job on a tag, before the release is created. Pull requests build and run the image on each architecture and push nothing.
2. **Identity.** `USER 10001:10001`. `WORKDIR /var/lib/tinyobserve` is created owned by that user, so a fresh named volume mounted there starts writable (checked in CI and locally). A bind mount needs a host `chown`.
3. **Config.** The file is mounted read-only at `/etc/tinyobserve/config.toml`, with the tokens inside it as in ADR 0012. `deploy/config.container.toml` listens on `0.0.0.0` because the container network needs it, and the Compose example publishes the ports on host loopback only, because there is no TLS. The file is mode 0644 in a 0700 host directory so uid 10001 can read it, like the 0444 copy in ADR 0012. Alternatively, `chown` it to 10001 and keep mode 0600.
4. **Shutdown.** The process handles SIGTERM and SIGINT and exits 0. As PID 1 it ignores a signal that has no handler, so a stop would end in SIGKILL after the grace period. It does not drain the writer. A batch gets 200 only after its WAL commit (ADR 0010), so every confirmed batch is durable when the signal arrives. A transaction that the exit interrupts before it commits is rolled back by SQLite at the next open. It was never confirmed, so the collector retries it. A commit that completes before the response is delivered stays durable, and the retry then stores the batch again. This is the at-least-once duplicate that ADR 0010 already accepts.
5. **Restart and health.** Compose sets `restart: unless-stopped`, because ADR 0010 needs a restart after exit 1. There is no healthcheck: scratch has no shell or `curl`, and tinyobserve has no health command.

Consequences:

- The container has no shell, so debugging uses `docker logs` and `docker cp`.
- 32-bit Raspberry Pi OS is not supported, because there is no armv7 binary.
- The first GHCR package is private until its visibility is switched once in the package settings.
- A load test limits memory with `docker run --memory` or `mem_limit`.

## Considered Options

- **`distroless/static`**: rejected. It adds a passwd file, CA certificates and `/tmp` that nothing uses, since the ntfy connector uses the bundled webpki roots.
- **Draining or joining the writer on shutdown**: rejected. It protects no confirmed batch and only turns retries into duplicates.
- **A health subcommand**: rejected. It adds binary surface outside this story.
- **Rebuilding the binary in the CI image build**: rejected. The image would differ from the released bytes.
