Browser tests for the UI. Test toolchain only, nothing here ships (ADR 0020).

Run them in the official Playwright image, so the host needs no browser libraries. From the repository root of a Linux x86-64 checkout:

    cargo build -p tinyobserve --locked --bin tinyobserve --example seed &&
      docker run --rm --init --ipc=host --user "$(id -u):$(id -g)" -e HOME=/tmp -e CI=true \
        -v "$PWD:/work" -w /work/e2e mcr.microsoft.com/playwright:v1.65.2-noble \
        sh -c 'npm ci && npx playwright test'

The image tag must match `@playwright/test` in package.json. Bump both together. The image already has the browser, so there is no `playwright install` step.

The binaries are built on the host and run in the image, which is Ubuntu 24.04 with glibc 2.39. A host with a newer glibc can build binaries that the image cannot run. If that happens, build them in a Linux container with glibc 2.39 or older, into the same target/debug paths.

The suite serves the built `target/debug/tinyobserve`, which embeds the UI assets when it is compiled. After you edit a file in crates/telemetry-ui/assets, rerun the `cargo build` line, or the suite still sees the old asset.

To take a screenshot of a tinyobserve that runs on the host, use a separate `docker run` of the same image with `--network host`, so that `127.0.0.1` reaches the host. Do not add it to the test command: the suite starts its own tinyobserve on port 18080.

`--user` keeps node_modules, .data and test-results owned by you with rootful Docker. `HOME=/tmp` gives npm a writable cache. `CI=true` makes the run reject `test.only`, as CI does.
