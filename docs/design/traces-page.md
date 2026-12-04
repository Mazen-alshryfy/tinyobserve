# Traces page

Design spec for story #18, "See a trace as a waterfall in the web page". It uses the tokens, components and rules in `README.md` and reuses the sign-in, header, nav, filter form, status line, notice, error panel, severity badge and detail groups of `logs-page.md` and `metrics-page.md`. Anything not said here works as on the logs page.

## Job

When a request in my homelab was slow or failed, I want to find its trace and see which span took the time or raised the error, so I can tell which service and which call to look at.

## What the API gives us

- `POST /api/traces/search`: `start_unix_nano`, `end_unix_nano` (at most 31 days), optional `service` (exact `service.name`), `operation` (exact span name), `min_duration_nanos` (duration of one matching span, not of the trace), `errors_only`, `limit` (default 20, at most 100) and `cursor`. A trace matches when one span in the range meets every set condition. `errors_only` needs any span with status code 2, anywhere in the trace.
- The answer is `traces` (newest first, by newest matching span) and `next_cursor`. A page can hold fewer traces than `limit`, or none, and still have a cursor, as on logs.
- Each summary: `trace_id`, `start_unix_nano`, `duration_nanos` (strings), `span_count`, `error`, `root` (`{service, name}`, `service` can be `null`; `root` itself is `null` when no root span is stored) and `incomplete`.
- `POST /api/traces/get` with `trace_id` (32 hex characters): the same summary plus `truncated` and `spans`, earliest first. The storage read returns at most 10,000 spans or about 2 MiB of stored span data, and the JSON response is at most 4 MiB. The response can hold zero spans, with `truncated` set. When fewer spans come back than `span_count`, `truncated` is `true`; `span_count` still holds the full count. `incomplete` is also `true` when `truncated` is.
- Each span: `span_id`, `parent_span_id` (empty for a root), `trace_state`, `flags`, `name`, `kind` (OTLP integer 0 to 5), `start_time_unix_nano`, `end_time_unix_nano`, `status_code` (0 unset, 1 ok, 2 error), `status_message`, `attributes`, `events` (`time_unix_nano`, `name`, `attributes`), `links` (`trace_id`, `span_id`, `trace_state`, `attributes`, `flags`), `resource_attributes`, `scope_name`, `scope_version`.
- Errors: `401`; `400` with `{"error"}` (range, limit, `trace_id must be 32 hex characters`); `404` `trace not found`; `503` with `Retry-After: 1` and `too many requests in flight`, `storage is not available`, `storage read timed out`, `search timed out` (search) or `query timed out` (get); `500` `search failed`.
- The search takes an `attributes` object that a single span must match exactly, typed as in the logs filter. There is no endpoint that lists services or operations.

## Flow

1. The operator follows "Traces" in the header nav, opens `/traces` directly, or follows "Open trace" from a log (see "From a log to its trace").
2. Decision: the URL hash holds a trace (`#trace=…`).
   - Yes: the page opens that trace at once (step 5). The search does not run yet.
   - No: the page reads the filters from the query string and runs the search (step 3).
3. Results view. The operator changes the time range or filters and selects Search. The list is replaced and the URL query string updated. "Load older traces" fetches the next page.
4. The operator selects a result. It is a link to `#trace=<id>`, so the browser adds a history entry and the page shows the trace view.
5. Trace view. The page fetches the trace and draws the header, any notices and the waterfall. The root span (or the span named in the hash) is selected and its details show.
6. The operator moves through the spans, collapses or expands branches, and selects a span to read its attributes, events and links. The hash records the selected span.
7. "Back to results" or the browser Back button returns to the results view with the list as it was. When the trace was opened from a link, the search runs then.
8. Exits:
   - Success: traces listed; a trace drawn whole.
   - Partial: a trace that is `incomplete` or `truncated`, spans whose parent is missing, a page with no traces but a cursor, the 1,000-trace cap.
   - Empty: no trace matches.
   - Blocked: a field error, an error panel (`404`, `503` after one retry, `500`, network, a malformed trace ID in the hash), or the sign-in view (`401`).

## Navigation, URL and the shared time range

- The page lives at `/traces`, served with the same `index.html`. The script picks the view from `location.pathname`, as for `/metrics`.
- The header nav gets a third link: "Logs", "Metrics", "Traces". Each page keeps the other two links' `href` set to `<path>?range=…[&from=…&to=…]`, as `metrics-page.md` describes. Only the time range is shared; the trace hash is never carried to another page.
- Search filters live in the query string, written with `history.replaceState` after each successful search: `range`, `from`, `to` (shared), `service`, `operation`, `min_ms`, repeated `attr` (one `key=value` each, or `qattr` when the line starts with a double quote, as on logs), `errors=1`. Unknown or invalid values fall back to the defaults without an error.
- The open trace lives in the hash: `#trace=<32 hex>` plus an optional `&span=<16 hex>`. Parse it with `URLSearchParams(location.hash.slice(1))`. Upper-case hex is accepted and shown in lower case.
  - Opening a result is a normal link to the hash, so the browser pushes a history entry. Back and Forward fire `hashchange`; the page shows the view the hash names. No click handler is needed on result rows.
  - Selecting a span rewrites the hash with `replaceState`, so a copied URL opens the same span without adding history entries.
  - Why the hash and not the query string: the hash can change without a reload, keeps the result list in memory, gives Back for free, and leaves the query string for the search filters.
- "Back to results": when the results view was shown earlier in this page load, it calls `history.back()`. Otherwise (the trace was opened from a link) it calls `history.pushState` with the URL minus the hash, shows the results view, and runs the search.

## Layout

### Header

```
wide:   | tinyobserve   Logs   Metrics   Traces                 [Sign out] |
narrow: | tinyobserve                [Sign out] |
        | Logs   Metrics   Traces               |
```

Same rules as `metrics-page.md`. The three links fit on the narrow nav row at 320 px. The `<h1>` "Traces" is visually hidden at the top of `<main>`, with `tabindex="-1"`.

### Results view, wide (48rem and up)

```
+---------------------------------------------------------------------------+
| tinyobserve   Logs   Metrics   Traces                        [Sign out]   |
+---------------------------------------------------------------------------+
| Time range      Service       Operation             Min. duration (ms)    |
| [Last 1 hour v] [timonier   ] [GET /cart         ]  [500      ]          |
| [x] Only traces with errors                                     [Search]  |
|                                                                           |
| Showing 50 traces, newest first. Times are in Europe/Paris.  status line  |
|                                                                           |
| 2026-11-29 14:03:27.512 ERROR timonier  GET /cart          620 ms 12 spans|
| 2026-11-29 14:03:20.003       timonier  GET /health          3 ms  1 span |
| 2026-11-29 14:02:58.411       (no service) (root span missing) 1.2 s 4 sp.|
| ...                                                                       |
|                          [Load older traces]                              |
+---------------------------------------------------------------------------+
```

- Form: the logs filter row. Widths: Time range `12rem`, Service `12rem`, Operation `flex: 1 1 14rem`, Min. duration `10rem`. The checkbox field sits on the last row next to Search. Custom From and To get their own row, as on logs. The logs "More filters" group (the attributes textarea) sits before Search, with the hint "One key=value per line, matched on one span. Put a value in quotes to match it as text. Quote a key that contains =, for example "flag=checkout.v2"=on."
- The list is an `<ol class="traces" aria-label="Traces, newest first">`. Each `<li>` holds one `<a href="#trace=<id>">`, a CSS grid with columns `[time] 23ch [status] 5ch [service] minmax(6rem, 12rem) [name] 1fr [duration] 8ch [spans] 9ch`, gap `--space-3`, padding `--space-2` `--space-3`, `min-height: var(--target)`, a 1 px `--color-border` line between rows. Service and name are cut with an ellipsis; duration and spans are right-aligned.
- Row links use `--color-text`, no underline. Hover: `--color-surface` background, as logs rows.

### Results view, narrow (below 48rem)

```
+------------------------------+
| tinyobserve       [Sign out] |
| Logs   Metrics   Traces      |
+------------------------------+
| Time range                   |
| [Last 1 hour             v]  |
| Service                      |
| [timonier                 ]  |
| Operation                    |
| [GET /cart                ]  |
| Min. duration (ms)           |
| [500                      ]  |
| [x] Only traces with errors  |
| [          Search          ] |
|                              |
| Showing 50 traces, newest... |
| 14:03:27.512 ERROR    620 ms |  row line 1
| timonier GET /cart  12 spans |  row line 2
|------------------------------|
| [    Load older traces     ] |
+------------------------------+
```

- Fields stack full width, gap `--space-3`. Search is full width.
- Row line 1: time (narrow format from logs), status badge, duration pushed right. Line 2: service, name (wraps, up to 2 lines with `line-clamp`), span count pushed right. Load older traces is full width.

### Trace view, wide (48rem and up)

```
+---------------------------------------------------------------------------+
| [Back to results]                                                         |
| GET /cart                                                     h2          |
| ERROR  timonier  2026-11-29 14:03:27.512  620 ms  12 spans                |
| Trace ID 0123456789abcdef0123456789abcdef                                 |
| [notice: Part of this trace is missing ...]       only when incomplete    |
| 12 spans. Times are in Europe/Paris.              status line             |
|                                                           [Expand all]    |
| +-------------------------------------------+ +-------------------------+ |
| |0 ms     155 ms    310 ms    465 ms  620 ms| | GET /cart        h2     | |
| |v GET /cart  timonier            620 ms    | | [Back to the waterfall] | |
| |[====================================]     | | Span                    | |
| |  v ERROR SELECT carts  postgres  410 ms   | |  Service   timonier     | |
| |       [==========================]        | |  Status    Error: ...   | |
| |    > cache.get  redis             12 ms   | |  ...                    | |
| |          [=]                              | | Span attributes         | |
| |  (parent missing) render          80 ms   | | Resource attributes     | |
| |                          [=====]          | | Events (1)              | |
| +-------------------------------------------+ | Links                   | |
|   waterfall, 3fr                              +-------------------------+ |
|                                                 span details, 2fr, sticky |
+---------------------------------------------------------------------------+
```

- The search form and results list are hidden while a trace is open. Nav and Sign out stay.
- Trace header: "Back to results" (secondary button), then the `<h2 id="trace-title" tabindex="-1">`, then a meta line in `--text-small` with gap `--space-3` that wraps: status badge (only when `error`), root service, start time (logs row format), duration, span count. Then "Trace ID" in `--color-text-muted` and the ID in `--font-mono` with `overflow-wrap: anywhere`.
- Notices (see "Incomplete and truncated traces") sit under the header, then the status line, then the toolbar: "Expand all" (secondary button), right-aligned, shown only while a branch is collapsed.
- Body: a grid `minmax(0, 3fr) minmax(0, 2fr)`, gap `--space-5`. The span details panel is `position: sticky; top: 0; max-height: 100vh; overflow-y: auto`, so it stays in view while a long waterfall scrolls.

### Trace view, narrow (below 48rem)

```
+------------------------------+
| tinyobserve       [Sign out] |
| Logs   Metrics   Traces      |
+------------------------------+
| [Back to results]            |
| GET /cart                    |
| ERROR timonier 14:03:27.512  |
| 620 ms 12 spans              |
| Trace ID 0123456789abcdef01  |
| 23456789abcdef               |
| 12 spans. Times are in ...   |
| 0 ms      310 ms      620 ms |  axis, 3 ticks
| v GET /cart          620 ms  |
| [==========================] |
|  v ERROR SELECT car… 410 ms  |
|      [=================]     |
|    > cache.get        12 ms  |
|          [=]                 |
|------------------------------|
| GET /cart                h2  |  span details, after the waterfall
| [Back to the waterfall]      |
| Span                         |
| Service                      |
| timonier                     |
| ...                          |
+------------------------------+
```

- One column. The details panel follows the waterfall. Its `<dl>` groups use the narrow logs layout (key above value).
- Selecting a span with a tap or Enter scrolls the details panel into view and moves focus to its heading. "Back to the waterfall" returns focus to the selected row and scrolls it into view.

### Waterfall rows

Every row has two lines at every width. One layout keeps the CSS small, and the bar line is never indented, so all bars share one time axis.

- Line 1, indented by depth: chevron slot (`1.5rem` wide), depth label (only past the cap), status badge (only for status code 2), span name, service, duration pushed right.
  - Indent: `padding-left: calc(min(var(--depth), var(--indent-cap)) * var(--indent))`, with `--depth` set per row (top level is 0).
  - Name: `--font-mono`, `--text-small`, `--color-text`. Service: `--text-small`, `--color-text-muted`, shown only on top-level rows and where it differs from the parent's service. Name and service share one line and are cut with an ellipsis; the full text is in the details panel.
  - Duration: `--font-mono`, `--text-small`, right-aligned, does not wrap.
  - A span whose parent is missing shows "(parent missing)" in `--color-text-muted` before its name.
  - Depth label: when `--depth` is past `--indent-cap`, line 1 starts with `L<level>` (for example `L12`) in `--color-text-muted`, `--font-mono`, `--text-small`, so rows past the cap still show their depth. `aria-hidden="true"`; `aria-level` carries it for assistive technology.
- Line 2, the bar track: full row width, height `--bar-height`, faint vertical grid lines at every 25% (`linear-gradient` in `--color-grid`, decorative). The bar inside is `--bar-height` tall, `--radius` corners, `margin-left: calc(var(--start) * 100%)`, `width: max(var(--bar-min), calc(var(--width) * 100%))`, and the track has `overflow: hidden`.
  - `--start` and `--width` are fractions of the trace duration, set with `element.style.setProperty`. The asset CSP (`default-src 'self'`) blocks `style` attributes in markup and `setAttribute("style", …)`, but allows the CSSOM.
  - Bar colour: `--color-accent`; status code 2: `--color-danger`. Both pass 3:1 on `--color-bg` and `--color-surface` (README table).
- Row: padding `--space-2` `--space-3`, gap `--space-1` between the lines, `min-height: var(--target)`, no divider lines (the bars separate rows). Hover: `--color-surface`.
- Selected row (`aria-selected="true"`): `--color-surface` background and a `--focus-width` inset left border in `--color-accent` (`box-shadow: inset var(--focus-width) 0 0 var(--color-accent)`), so selection shows by shape as well as colour and the layout does not move.
- Chevron: the logs `.chev` glyphs, "▸" collapsed and "▾" expanded, `aria-hidden="true"`. Leaf rows keep the empty slot so names align. A pointer press on the chevron slot (1.5rem by the full row height, above 24 by 24 px) toggles; a press anywhere else on the row selects.

The time axis sits above the first row with the same horizontal padding as the bar track: tick labels at 0, 25, 50, 75 and 100% of the trace duration in the wide layout, and at 0, 50 and 100% in the narrow layout. `--font-mono`, `--text-small`, `--color-text-muted`. The first label is left-aligned, the last right-aligned, the others centred on their tick. The axis is `aria-hidden="true"`; each row states its own offset in text.

## Waterfall rules

### Building the tree

1. Index the returned spans by `span_id`. When an ID appears twice, the first span keeps the index entry and children attach to it; the later one still renders as its own row.
2. A span is a true root when `parent_span_id` is empty or only zeros.
3. A span whose parent ID is not in the index is an orphan. It renders at the top level with "(parent missing)". This covers spans cut off by retention, by `truncated`, and broken instrumentation.
4. After walking down from the top-level spans, any span not reached (a parent cycle) also renders at the top level as an orphan. Every returned span appears exactly once.
5. Top-level rows and siblings are ordered by start time, then by API order.

### Time axis

- `t0` is the earliest `start_time_unix_nano` among the returned spans; the end is the latest `end_time_unix_nano`. The axis uses the returned spans, not the summary, so a truncated trace still fills the width.
- A span with an end before its start has duration 0. When the whole trace lasts 0 ns, every bar sits at the left at `--bar-min` and the axis shows only "0 ms".
- Use `BigInt` for nanosecond arithmetic before converting to fractions, as `millis()` does on logs.

### Durations

Format with 3 significant digits and the largest unit that keeps the number at 1 or more: `850 ns`, `12.3 µs`, `410 ms`, `1.24 s`; from 60 s, `2 min 5 s`; from 1 hour, `1 h 12 min`. The same function formats row durations, offsets, axis ticks and the results list.

### Large and deep traces

- Up to 500 returned spans, every branch starts expanded.
- Above 500, rows at level 3 and deeper start collapsed (levels 1 and 2 show), and the "Expand all" button shows. The status line says so (see "States").
- Build the DOM of a branch's rows the first time that branch is shown, not upfront, so a 10,000-span trace does not create 10,000 hidden rows on load.
- Indent cap: `--indent-cap` is 4 in the narrow layout and 16 in the wide layout, with `--indent` at `0.75rem`. At 320 px that leaves about 100 px for the name and service at the cap. Deeper rows keep the capped indent and show the `L<level>` label.
- Collapse state is not stored. A new trace starts from the defaults above.

### Selection and the hash

- On load, the selected span is the one named by `span=` in the hash if it is in the trace, otherwise the first true root, otherwise the first row. Its ancestors are expanded and its row is scrolled into view.
- When `span=` names a span that is not in the returned spans, the page selects the default span and the status line adds "The linked span is not in this trace."

## Span details panel

A `<section class="detail" aria-labelledby="span-title">` with `--color-surface` background, padding `--space-3`, `--radius`. It reuses the logs `group()` rendering: `<h2>` per group, sorted keys, "None" for an empty group, pretty JSON for objects.

1. `<h3 id="span-title" tabindex="-1">` with the span name, `overflow-wrap: anywhere`. (The panel heading is `<h3>` because the trace title is the `<h2>`; group headings inside the panel are `<h3>` too, styled like the logs `.detail h2`.)
2. "Back to the waterfall", a secondary button.
3. "Span": Service; Status ("Unset", "OK", or "Error", then `status_message` after ": " when present); Kind (0 "Unspecified", 1 "Internal", 2 "Server", 3 "Client", 4 "Producer", 5 "Consumer", other numbers as the number); Start (local full time, then the UTC ISO time with nanoseconds, as logs "Time"); Offset ("120 ms after the trace start"); Duration; Span ID; Parent span ID (the ID, then " (not stored)" for an orphan; "None" for a root); Trace state (omitted when empty); Flags (omitted when 0); Scope (omitted when both parts are empty).
4. "Span attributes", "Resource attributes".
5. "Events (N)": an `<ol>` in time order. Each item: a line with the offset from the span start (`+12.3 ms`) and the event name in `--font-mono`, then the event attributes as a `<dl>`. "None" when there are no events.
6. "Links (N)": an `<ol>`. Each item: "Trace ID" as a link to `#trace=<id>&span=<span id>` (for the current trace too, which then only selects the span), "Span ID", trace state when set, and the attributes. "None" when there are no links.

All values are selectable text.

## Incomplete and truncated traces

Shown as notices (`.notice`) under the trace header. Both can show at once, truncated first.

| Condition | Heading | Text |
|---|---|---|
| `truncated` | This trace is too large to show whole | Showing the first {returned} of {span_count} spans, earliest first. Spans after that are left out. |
| `incomplete` and not only because of `truncated` (`root` is `null`, or an orphan exists that truncation does not explain) | Part of this trace is missing | Some spans of this trace are not stored, often because retention deleted an older day. Spans whose parent is missing are shown at the top level and marked "(parent missing)". |

With `root: null`, the trace title is "Trace without a root span" and the meta line shows "(no service)". In the results list, a `root: null` row shows "(no service)" and "(root span missing)" in `--color-text-muted` in place of the service and name, and an `incomplete` row with a root adds " (incomplete)" in `--color-text-muted` after the name. These are text cues, not colour.

## From a log to its trace

On the logs page, in an expanded row's "Details" group, the "Trace ID" value is followed by a space and a link "Open trace" to `/traces?range=<logs range params>#trace=<trace_id>&span=<span_id>` (`&span=` only when the log has a span ID). It is a plain link: middle-click and "open in new tab" work. The ID text stays plain so it can still be selected and copied. The link is only added when `trace_id` is 32 hex characters and not all zeros.

## Fields

| Field | Control | Maps to | Notes |
|---|---|---|---|
| Time range | The shared `<select>` and Custom From and To, moved into this form by script as on metrics | `start_unix_nano`, `end_unix_nano` | Same presets, default Last 1 hour, same checks. |
| Service | `<input type="text" list="trace-services" autocomplete="off" spellcheck="false">` with a `<datalist>` | `service` | Suggestions: distinct `root.service` values seen in loaded results this visit. Trimmed. Empty sends nothing. |
| Operation | `<input type="text" list="trace-operations" autocomplete="off" spellcheck="false">` with a `<datalist>` | `operation` | Suggestions: distinct `root.name` values seen in loaded results. Trimmed. |
| Min. duration (ms) | `<input type="text" inputmode="decimal" autocomplete="off">` | `min_duration_nanos` | Milliseconds, decimals allowed (`0.5`). Sent as a decimal string of `round(ms * 1,000,000)`. Empty or 0 sends nothing. |
| Only traces with errors | `<input type="checkbox">` inside its `<label>`, label row at least `--target` high, `accent-color: var(--color-accent)` | `errors_only` | Unchecked sends nothing. |

The search sends `limit: 50`. The page keeps at most 1,000 traces loaded, as logs keeps 5,000 rows.

### Client-side checks

| Check | Field | Message |
|---|---|---|
| Range checks | From, To | Same messages as logs |
| Min. duration not a number, or negative | Min. duration (ms) | "Error: Enter a duration in milliseconds, 0 or more." |
| Hash `trace=` not 32 hex characters | none (error panel) | See "Error copy" |

## States

### Results view

| State | What the operator sees | Status line | Focus |
|---|---|---|---|
| Initial search | Form with URL values or defaults, empty list | "Searching…" | unchanged |
| Searching again | Previous list at `opacity: 0.6`, `aria-busy="true"`; Search aborts and restarts, as logs | "Searching…" | unchanged |
| Results | List | "Showing 50 traces, newest first. Times are in Europe/Paris." ("1 trace" for one) | unchanged |
| Empty | Notice "No traces found" / "Nothing matches these filters between 13:03 and 14:03 today. Try a wider time range or remove a filter." | "No traces found." | unchanged |
| Page with no traces but a cursor | Button stays | "No more matches in this stretch. Older traces may still match." | unchanged |
| Loading older | Button text "Loading…", ignores presses | unchanged | on the button |
| Exhausted | "No older traces in this range." in `--color-text-muted` | | end note if the button had focus |
| Cap | "1,000 traces loaded. Narrow the time range or filters to see older ones." | | end note if the button had focus |
| Field error | Field error, `aria-invalid`, no request | unchanged | first invalid field |
| `503` | Retried once after `Retry-After` (the `post` helper). Then the error panel. | "Searching…" during the retry | panel heading |
| `400`, `500`, network | Error panel "The search did not work", sentence, "Try again". List cleared (new search) or kept (load older), as logs. | "The search did not work." | panel heading, or the retry button for load older |
| `401` | Sign-in view, "Your session has ended. Enter the token again." After sign-in, the page reruns what it was doing: the search, or opening the trace in the hash. | | token input |

### Trace view

| State | What the operator sees | Status line | Focus |
|---|---|---|---|
| Loading | "Back to results" and the title "Loading trace" (the previous trace's header and waterfall are removed) | "Loading trace…" | unchanged |
| Loaded | Header, notices, axis, waterfall, details of the selected span | "12 spans. Times are in Europe/Paris." | the trace `<h2>`, or the selected row when the hash named a span |
| Loaded, more than 500 spans | As loaded, deeper levels collapsed, "Expand all" shown | "2,400 spans. Levels 3 and deeper are collapsed. Times are in Europe/Paris." | as loaded |
| Partial: incomplete, truncated, orphans | Notices, "(parent missing)" rows | as loaded; when truncated: "Showing 10,000 of 12,345 spans. …" | as loaded |
| Linked span missing | Default span selected | adds "The linked span is not in this trace." | as loaded |
| `404` | Error panel "Can't open the trace" / not-found sentence, and "Back to results" (no Try again) | "The trace did not load." | panel heading |
| Malformed `trace=` in the hash | Same panel with the invalid-link sentence; no request | "The trace did not load." | panel heading |
| `503` | Retried once, then the panel with the busy sentence and "Try again" | "Loading trace…" during the retry | panel heading |
| `400`, `500`, network | Panel with the sentence and "Try again" | "The trace did not load." | panel heading |
| `401` | Sign-in view, then the trace reopens | | token input |

Focus and disabled: every control and the tree have the README focus outline; on a tree row the outline wraps the whole row. Nothing is disabled.

## Error copy

Panel heading: "The search did not work" (results), "Can't open the trace" (trace view).

| Cause | Sentence |
|---|---|
| `404` | "No spans are stored for this trace ID. It may be older than the retention period, or the ID may be wrong." |
| Malformed hash | "This link does not hold a valid trace ID. A trace ID is 32 hexadecimal characters." |
| `503` `search timed out` | Logs sentence: "The search took too long. Try a shorter time range or add a filter." |
| `503` `query timed out`, `storage read timed out` (trace view) | "Opening the trace took too long. Try again in a moment." |
| `503` `storage read timed out` (search) | The logs timeout sentence. |
| `503` `too many requests in flight` | Logs sentence. |
| `503` `storage is not available` | "The storage is not available. Check that tinyobserve is running correctly, then try again." (Make the existing logs sentence say "storage" instead of "log storage" so one sentence serves every page.) |
| `400` | "The server refused the search: {error}." / "The server refused the request: {error}." |
| `500`, unknown | "The server could not run the search. Check the tinyobserve logs, then try again." (search) / "The server could not open the trace. Check the tinyobserve logs, then try again." |
| Network | Logs `NETWORK_ERROR` sentence. |

`storage read timed out` is not in `BUSY_SENTENCES` today, so logs and metrics also fall back to the generic sentence for it. Add it while doing this story.

## Accessibility

### Results view

- Focus order: Skip to results, Logs, Metrics, Traces, Sign out, Time range, (From, To), Service, Operation, Min. duration (ms), Only traces with errors, Search, each result link, Load older traces.
- Result links are ordinary links: Tab moves between them, Enter opens. The accessible name is the visible text, for example "2026-11-29 14:03:27.512 ERROR timonier GET /cart 620 ms 12 spans".

### Trace view: tree semantics

A single-select ARIA tree, not a treegrid: each row is one item with no separate cells to navigate, so `tree` gives the right announcements with less script.

- `<ul role="tree" aria-labelledby="trace-title">`, flat. Each row is `<li role="treeitem">` with `aria-level` (1 for top level), `aria-setsize`, `aria-posinset`, `aria-selected`, and `aria-expanded` only when it has children. Rows of a collapsed branch are `hidden` (or not built yet). A flat list keeps every bar track the same width.
- Roving tabindex: the tree is one Tab stop. The selected row has `tabindex="0"`, all others `-1`. Tab from outside lands on the selected row; the next Tab leaves the tree for "Back to the waterfall".
- Keys (WAI-ARIA tree pattern):
  - Down / Up: next / previous visible row.
  - Right: on a collapsed row, expand; on an expanded row, move to its first child; on a leaf, nothing.
  - Left: on an expanded row, collapse; otherwise move to the parent row.
  - Home / End: first / last visible row.
  - Selection follows focus: moving to a row selects it, updates the details panel and the hash. The panel is not a live region, so arrowing does not flood a screen reader.
  - Enter or Space: move focus to the details heading (`#span-title`). "Back to the waterfall" returns focus to the selected row.
- Accessible name of a row: its line 1 text in visual order, plus visually hidden text for the offset. For example: "ERROR SELECT carts postgres 410 ms, starts at 120 ms". An orphan: "(parent missing) render 80 ms, starts at 500 ms". The bar line, the chevron and the depth label are `aria-hidden="true"`.
- Collapsing a branch that holds the focused row is impossible from the keyboard (Left on an expanded row keeps focus on it). With a pointer, collapsing a branch that holds the selected row selects the collapsed row.

### Both views

- `<h1>` "Traces" (visually hidden). Document title "Traces · tinyobserve"; with a trace open, "Trace GET /cart · tinyobserve" ("Trace 0123abcd · tinyobserve", the first 8 hex characters, when `root` is `null`).
- Each view has one `role="status"` line. Error panels use `role="alert"`. Notices are not live regions; their text is reached in reading order after the title, before the tree.
- After a trace loads, focus moves to the trace `<h2>` (or the selected row for a hash with `span=`). After "Back to results", focus returns to the result link that opened the trace when it is still in the list, otherwise to the `<h1>`.
- Error status uses the text badge "ERROR" (`.sev sev-error`) in rows, the header and the results list. Colour of the bar is a second cue only.
- Targets: rows at least `--target` high; chevron slot at least 24 by 24 px; buttons and the checkbox label at least `--target` high.
- At 320 px and at 200% zoom nothing scrolls sideways: names are cut or wrapped, IDs use `overflow-wrap: anywhere`, bars are percentages of the track.

## Responsive summary

| Width | Results view | Trace view |
|---|---|---|
| 320 px | Stacked fields; two-line rows; nav on its own header row | One column; indent cap 4; axis ticks 0/50/100%; details after the waterfall, focus moves there on tap or Enter |
| 375 px | As 320 | As 320, about 55 px more for names |
| 768 px | Wide form row (wraps to two rows); one-line grid rows | Two columns 3fr / 2fr (waterfall about 440 px, details about 290 px with stacked key and value); indent cap 16; five ticks |
| 1280 px | As 768, one form row | As 768, waterfall about 690 px |
| 200% zoom on 1280 | Narrow layout | Narrow layout |

Light and dark: only existing colour tokens are used, so both themes follow `prefers-color-scheme` with no new pairs to measure. Bars and selection are on `--color-bg` and `--color-surface`, already measured.

## Tokens

New tokens, added to `README.md`:

| Token | Value | Use |
|---|---|---|
| `--bar-height` | `0.5rem` | Waterfall bar and track height |
| `--bar-min` | `2px` | Minimum bar width, so a 0 ns span still shows |
| `--indent` | `0.75rem` | Indent per tree level |
| `--indent-cap` | `4`, `16` from `48rem` up | Deepest level that still indents (unitless) |

Existing tokens used: `--color-bg`, `--color-surface` (hover, selected row, details panel), `--color-text`, `--color-text-muted` (service, axis, depth label, muted states), `--color-border` (results dividers), `--color-accent` (bars, selection border, focus), `--color-danger` (error bars, panel border), `--color-sev-error` (ERROR badge), `--color-grid` (track grid lines), `--font-mono`, `--font-sans`, `--text-small`, `--text-title`, `--weight-bold`, `--space-1` to `--space-5`, `--radius`, `--target`, `--focus-width`, `--content-max`.

## Copy

| Element | Text |
|---|---|
| Nav | Logs, Metrics, Traces |
| Heading (hidden) | Traces |
| Field labels | Time range, From, To, Service, Operation, Min. duration (ms), Only traces with errors |
| Service hint | Exact service.name of a span. Leave empty for all services. |
| Operation hint | Exact span name, for example GET /cart. |
| Min. duration hint | Matches a span at least this long, not the whole trace. |
| Search button | Search |
| Load button | Load older traces / Loading… |
| Back buttons | Back to results, Back to the waterfall |
| Expand button | Expand all |
| Trace title without root | Trace without a root span |
| Missing values | (no service), (root span missing), (incomplete), (parent missing), None |
| Detail group headings | Span, Span attributes, Resource attributes, Events (N), Links (N) |
| Offset | 120 ms after the trace start / starts at 120 ms (screen readers) |
| Status values | Unset, OK, Error |
| Log link | Open trace |
| Retry | Try again |

All other copy is in the state, notice and error tables above.

## Size

The always-loaded assets (`index.html`, `app.css`, `app.js`, `favicon.svg`) are 60,335 bytes against the `assets_stay_within_budget` limit of 61,440. The trace page code does not fit in the remaining space, so it ships as `traces.js` and `traces.css`, loaded only on `/traces` (like `uplot.js`). They total 35,633 bytes against their own limit of 40 KiB. `index.html` holds only the three-page nav and a skeleton traces view; the script builds the form, list and trace view.

Choices made to keep the page small:

- No library, canvas or SVG. Bars are `<div>`s placed by two CSS custom properties.
- A flat ARIA tree instead of a treegrid or nested groups: no cell navigation, one row layout.
- One two-line row layout at every width; the wide layout only changes the page grid and two tokens.
- Reuse instead of new code: the moved time range and Custom fields, `post`, `failure`, `fieldError`, `showSignin`, `setStatus`, `between`, `rowTime`, `utc`, `group()`, `entries()`, the `.detail`, `.sev`, `.chev`, `.notice`, `.error-panel`, `.status` and `.more` styles, and the logs load-older logic.
- Most of the trace view DOM (rows, details panel) is built by script from `el()`, so `index.html` grows only by the form, the list and empty containers.
- Left out: colour per service, a minimap, span search, event markers on bars, span typeahead, Collapse all, and a sticky time axis.

## Affected surfaces

Hints for the architect to verify:

- `telemetry-ui` `asset()`: `/traces` serves `INDEX`; update `allowed_paths_return_content` and add `/traces/` to the rejected paths. Budget test per open decision 1.
- `index.html`: the Traces nav link in all three headers, the traces view section (form, status, notices, panels, list, trace view containers).
- `app.css`: results rows, trace header, waterfall rows and bars, axis, tree selection, the two-column trace layout, new tokens.
- `app.js`: `PAGE` and `TITLES` learn `traces`; `showView` a fourth view; `updateNav` must handle three pages (today it assumes the other page is the one that is not current); `BUSY_SENTENCES` gains `storage read timed out` and the neutral storage sentence; the logs `details()` adds the "Open trace" link; new search, hash routing, tree building, keyboard handling and details panel.
- `docs/install.md` only if the page is mentioned there.
- `README.md` (design): new tokens (done with this spec).

## UI acceptance criteria

Navigation and URL:

1. All three pages show Logs, Metrics and Traces in the header, the current one with `aria-current="page"`; the range carries between all three in both directions.
2. Selecting a result changes the URL to `#trace=<id>` and shows the trace. Browser Back returns to the same results list without a new search request; Forward reopens the trace.
3. Reloading `/traces?range=6h#trace=<id>&span=<id>` opens that trace with that span selected and in view, and sends no search request until Back to results.
4. Selecting another span updates `span=` in the hash without adding a history entry.
5. On the logs page, an expanded log with a trace ID shows "Open trace", which opens `/traces` with the logs range in the query and the log's span selected.

Results view:

6. Each filter changes the request as the field table says; `min_ms=0.5` sends `"min_duration_nanos": "500000"`; the URL updates after the search and a reload restores the form and results.
7. Each row shows start time, an ERROR label for error traces, service, root name, duration and span count. A `root: null` row shows "(no service)" and "(root span missing)"; an incomplete row with a root shows "(incomplete)".
8. Empty, load older, exhausted, empty-page-with-cursor and 1,000-trace cap states show the copy above.

Trace view:

9. Spans nest by `parent_span_id`, ordered by start time, and every returned span appears exactly once, including a span whose parent is not stored (top level, "(parent missing)") and spans in a parent cycle.
10. Bars share one time axis: a span starting at half the trace duration has its bar's left edge at the middle of the track at every indent depth; a 0 ns span shows a bar at least `--bar-min` wide.
11. Error spans show the ERROR text label in the row and in the details status; the bar uses `--color-danger`.
12. Selecting a span by click, tap or keyboard shows its span group, attributes, resource attributes, events and links. Link trace IDs open the linked trace.
13. An incomplete trace and a truncated trace show their notices with real counts; a `root: null` trace has the title "Trace without a root span".
14. A trace with more than 500 spans opens with levels 3 and deeper collapsed, says so in the status line, and "Expand all" expands every branch.
15. At 320 px, a 30-level deep trace indents no further than level 4, rows past it show `L<level>`, and no horizontal scrollbar appears. At 768 px and up the cap is 16 and the details panel stays in view while the waterfall scrolls.
16. `404`, a malformed hash, `503` (after one retry), `500` and network failure each show the trace panel with the copy above; `404` and the malformed hash offer only "Back to results".

Accessibility:

17. The tree is one Tab stop; Up, Down, Left, Right, Home, End, Enter and Space behave as listed; a screen reader announces each row's name, level, position, expanded state and selection.
18. Focus moves to the trace heading after a trace loads and back to the opening result link after Back to results.
19. The whole flow (search, open, navigate spans, read details, open a linked trace, go back) works with the keyboard alone with a visible focus outline at every stop.
20. Both themes use only README tokens; every pair passes the README contrast table.
21. Rows, buttons and the checkbox label are at least 44 px high; the chevron target is at least 24 by 24 px.
22. The network panel shows requests to the page's own origin only; no new third-party file is added.

## Dependencies

- Existing: README tokens and components, the logs and metrics page helpers, the session cookie, `POST /api/traces/search` and `POST /api/traces/get` (#17).
- Must land first or with this story: the `/traces` asset route, the new tokens, the three-page `updateNav`, and the budget decision.
- No new third-party dependency.

## Open decisions

Defaults are chosen; change them if the lead disagrees.

1. Asset budget. Decided: the traces code is `traces.js` and `traces.css`, loaded only on `/traces`, with their own 40 KiB cap. The always-loaded 60 KB budget is unchanged.
2. Opening a trace from a link does not run the search until Back to results. Saves a heavy query on every "Open trace" from logs. Default: yes.
3. Logs to trace link carries the logs time range. Default: yes, so Back to results lists traces of the same period.
4. Span selection follows keyboard focus. Default: yes (single-select tree, panel not live).
5. No colour per service in bars. Default: one bar colour plus service text, because eight series colours would not cover many services and colour alone cannot carry the service.
6. Results page size 50 and a 1,000-trace cap. Default: as stated.

## Out of scope

A link from a trace or span to its logs (the logs API has no trace ID filter), span search inside a trace, a service map, comparing traces, event markers on bars, a minimap, typeahead in the tree, and saved searches. Add them when an operator asks.
