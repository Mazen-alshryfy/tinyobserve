# Notifications go through a persisted outbox and are delivered in order per Connector

An Alert change is stored for each Connector of its Monitor and retried across restarts until its row is deleted after a delivery or marked failed by the give-up rule below. The outbox is the `notifications` table in `alerting.sqlite` (ADR 0007). A row is written with the change and deleted after the Connector accepts it. Delivery is at least once, as ADR 0007 says. The ntfy client is the only outbound TLS in the process. The listeners have none (ADRs 0004 and 0012).

1. **Written with the change.** `SqliteAlertStore::record` inserts one `notifications` row per entry of `Change.connectors`, which the evaluator fills with each Connector of the Monitor once, in the same transaction as the compare-and-set on the Alert and the `changes` row. A new Alert that starts `ok` writes none, and neither does a stale change.
2. **Delivered from the outbox.** Every `EVALUATION_INTERVAL` (1 s), `dispatch` reads the pending rows, at most `BATCH` (100) per Connector, ordered by id. The Connector config is read live, so a SIGHUP applies to rows already pending. A delivered row is deleted. If the delete fails, the row stays pending and is sent again at the next tick.
3. **In order per Connector.** A row that is not yet due, or that just failed, blocks the later rows of its own Connector for that tick. Other Connectors are not held behind it, but sends run one after another, so a slow send can delay them. A row that was given up does not block.
4. **Every failure is retried.** A non-2xx reply, the 10 s timeout, a TLS error, a bad token header and an unknown or removed Connector all count. There is no permanent error class. The wait is the age of the Notification, clamped between `MIN_BACKOFF` (10 s) and `MAX_BACKOFF` (1 hour), so it roughly doubles and stops at 1 hour.
5. **Given up after 24 hours.** The age is checked only after a failed attempt. The first failed attempt at or after `MAX_AGE` (24 h from the Alert change) marks the row failed and logs it. Once that state is stored, the row is never sent again. If the store fails at that point, the row stays pending and the next tick tries again. So 24 h is a threshold, not a deadline. The row is kept, and the Alert shows `notification_failed` (ADR 0008).
6. **Pruned.** Every `PRUNE_INTERVAL` (1 hour, first run on the first tick), `changes` and failed Notifications older than `KEEP` (30 days) are deleted. A failed Notification counts from its give-up. Pending rows are never pruned.
7. **Outbound TLS trust.** The ntfy and webhook clients are separate copies of the same code, as ADR 0003 item 4 allows. An `https` server or webhook URL uses rustls with the ring provider and the Mozilla roots bundled by `webpki-roots`. There is no system store, no config key for a private CA, and no self-signed certificate. The release binary is static musl, and the deb depends only on systemd, so `ca-certificates` can be absent and an OS store can be empty, which would fail every `https` send. The roots come from `webpki-roots`, which has few dependencies, where `rustls-platform-verifier` pulls in more. A TLS error is retried like any failure. An `http` URL stays plain.

Store errors after startup follow ADR 0010: the outbox logs them and retries at the next interval.

Consequences:

- A crash, or a store error, between a Connector accepting a Notification and the row delete sends it again. The duplicate is accepted.
- A failing Connector holds back its own later Notifications until its failing row is delivered or given up, which is at least 24 h when the Connector stays down. That is the price of keeping a recovery behind its firing. Other Connectors are not held back by its backoff, though a failing send can delay them by up to the 10 s timeout per attempt.
- A bad token or a removed Connector retries for 24 h before the row is given up.
- The root list changes only with a release. A certificate authority newer than the bundled list fails with `UnknownIssuer` until tinyobserve is upgraded.
- A private CA or a self-signed certificate is not supported. Use `http` on a trusted network, or a public certificate.

## Considered Options

- **Send inline from the evaluator, with no outbox**: rejected. A crash or an outage of the Connector loses the Notification.
- **Mark sent before sending, at most once**: rejected. A crash in between loses a page.
- **A global FIFO across Connectors**: rejected. One Connector that is down stalls all the others.
- **No ordering**: rejected. A recovery could reach the Connector before its firing.
- **Exponential backoff with an attempt counter**: not done. The wait derived from the age needs no extra column.
- **Treating 4xx replies as permanent**: not done. Every error retries, so a fixed token or a restored topic recovers without a manual step.
- **The OS root store, with `rustls-native-certs` or `rustls-platform-verifier`**: rejected. It is empty without `ca-certificates`, and it adds dependencies.
- **A config key for a private CA**: not done. It can be added later.
