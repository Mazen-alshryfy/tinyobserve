Browser tests for the UI. Test toolchain only, nothing here ships (ADR 0020).

    cargo build -p tinyobserve --bin tinyobserve --example seed
    cd e2e && npm ci && npx playwright install --only-shell chromium && npm test
