# Dashboards page

Design spec for story #181, "Show a Dashboard of charts defined in the config file" (epic #3). It uses the tokens, components and rules in `README.md` and reuses the header, nav, time range field, status line, notice, error panel and the whole chart region of `metrics-page.md`. Anything not said here works as on the metrics page.

## Job

When I do my daily check of a service, I want to open a page of charts I defined once, so I can see how it is doing in one click instead of rebuilding the same metric searches.

## What the page needs from the API

- The Dashboard definitions, behind the session check. Proposed shape, for the architect to confirm:

```json
{
  "dashboards": [
    {
      "name": "timonier",
      "title": "timonier overview",
      "range": "6h",
      "panels": [
        {"kind": "timeseries", "title": "Request rate",
         "query": {"metric": "http.server.request.duration", "aggregation": "rate", "by": ["http.route"], "attributes": {}}}
      ]
    }
  ]
}
```

- `name` is the stable ID used in the URL (like a Monitor's `name`). `range` is one of the picker values (`15m`, `1h`, `6h`, `24h`, `7d`, `31d`). Dashboards and Panels come in config order.
- Each Panel then calls `POST /api/metrics/query` exactly as the metrics page does, with the step from `autoStep()` and the start from `alignStart()`.
- Units come from one `POST /api/metrics/names` call per time range, as on the metrics page. If it fails, or a metric is not in it, that Panel shows no unit. It never blocks the charts.

## Flow

1. The operator follows "Dashboards" in the header nav, or opens `/dashboards` directly. Signed out, they see the sign-in view and come back here after it.
2. The page fetches the Dashboard definitions.
3. Decision: the URL has `name`.
   - No: list view. Zero Dashboards gives the "No dashboards yet" notice.
   - Yes and known: Dashboard view (step 4).
   - Yes and unknown: the "Dashboard not found" notice with a link to the list.
4. Dashboard view. The range is the URL `range` (and `from`, `to`), or the Dashboard's default. The page writes it to the URL with `history.replaceState`, draws one empty Panel card per Panel in config order, then runs the Panel queries, two at a time in config order.
5. The operator changes the time range. Every Panel reloads for the new range and the URL is updated.
6. Exits:
   - Success: every Panel drawn.
   - Partial: some Panels empty or failed while others drew; a Panel with more than 8 lines; gaps.
   - Blocked: the definitions failed (page error panel), `401` (sign-in view).

Two queries at a time, because the API serves at most 4 requests at once (`MAX_IN_FLIGHT`) and a `503` costs a retry. Panels fill in from the top.

## Navigation and URL

- The page lives at `/dashboards`, served with `index.html` like `/metrics` and `/traces`. One more path in `asset()` and its test list.
- The header nav gets a fourth link: "Logs", "Metrics", "Traces", "Dashboards". The existing `.pages` row already wraps, so at 320 px the four links take two rows; each stays `--target` high.
- URL shape:
  - List: `/dashboards`
  - Open: `/dashboards?name=timonier&range=6h`, or `&range=custom&from=…&to=…` with the same formats as the other pages.
- Opening a Dashboard from the list is a normal link (`href="/dashboards?name=<name>"`), so Back returns to the list. The range is added by `replaceState` on open.
- The Dashboards nav link carries no range: a Dashboard opens on its own default range. From an open Dashboard, the Logs, Metrics and Traces links carry its range, as `updateNav()` does today.
- An invalid `range`, `from` or `to` falls back to the Dashboard's default without an error, as on the other pages.

## Layout

### List view

```
wide and narrow:
+---------------------------------------------------------------+
| tinyobserve   Logs   Metrics   Traces   Dashboards [Sign out] |
+---------------------------------------------------------------+
| 2 dashboards.                                    status line  |
|                                                               |
| timonier overview                                    3 panels |
| ------------------------------------------------------------- |
| Home network                                         5 panels |
+---------------------------------------------------------------+
```

- `<h1>` "Dashboards" visually hidden at the top of `<main>`, `tabindex="-1"`, as on the other pages.
- `<ul class="dashboard-list">`. Each `<li>` holds one `<a>`: a flex row, title in `--color-text` `--weight-bold`, panel count in `--color-text-muted` `--text-small` pushed right. `min-height: var(--target)`, padding `--space-2` `--space-3`, 1 px `--color-border` line between rows, like the trace list. Long titles wrap (`overflow-wrap: anywhere`); in the narrow layout the count drops under the title.
- Hover: underline the title. Focus: the README outline on the `<a>`.

### Dashboard view, wide (48rem and up)

```
+---------------------------------------------------------------------------+
| tinyobserve   Logs   Metrics   Traces   Dashboards            [Sign out]  |
+---------------------------------------------------------------------------+
| All dashboards                                                            |
| timonier overview                                              h1         |
| Time range                                                                |
| [Last 6 hours v]  [Update charts]                       (Variable later)  |
|                                                                           |
| 3 panels, last 6 hours. Times are in Europe/Paris.          status line  |
|                                                                           |
| +--------------------------------+  +--------------------------------+    |
| | Request rate                h2 |  | Latency p95                 h2 |    |
| | requests/s                     |  | s                              |    |
| |  chart                         |  |  chart                         |    |
| | Latest values                  |  | Latest values                  |    |
| | [x] ---- /api/orders  12.4     |  | [x] ---- /api/orders  1.18 s   |    |
| | > Show data as a table         |  | > Show data as a table         |    |
| +--------------------------------+  +--------------------------------+    |
| +--------------------------------+                                        |
| | CPU                            |                                        |
| | ...                            |                                        |
| +--------------------------------+                                        |
+---------------------------------------------------------------------------+
```

- "All dashboards": a plain link to `/dashboards`, `--text-small`, `min-height: var(--target)`.
- `<h1>` is the Dashboard title, visible, `--text-title`, `--weight-bold`. The nav still marks Dashboards as current.
- Range form: the existing `.filters` row with the moved `range-field` and `custom-range` (as `moveFields()` does for metrics) and a secondary button "Update charts". There is no primary button: the view has no main action besides reading. Custom From and To take their own row, as on the other pages. The Variable `<select>` of a later story goes in this row, before Time range.
- Panel grid: `display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: var(--space-4)`. Panels fill row by row in config order; an odd last Panel sits alone on the left.
- Room for later kinds: a full-width Panel (logs) uses `grid-column: 1 / -1`; a run of value tiles goes in one full-width child with its own flex row. Neither is built now.

### Dashboard view, narrow (below 48rem)

```
+------------------------------+
| tinyobserve       [Sign out] |
| Logs   Metrics   Traces      |
| Dashboards                   |
+------------------------------+
| All dashboards               |
| timonier overview            |
| Time range                   |
| [Last 6 hours            v]  |
| [      Update charts       ] |
| 3 panels, last 6 hours. …    |
| +--------------------------+ |
| | Request rate             | |
| |  chart                   | |
| | Latest values            | |
| | [x] ---- /api/orders     | |
| |          12.4 requests/s | |
| +--------------------------+ |
| +--------------------------+ |
| | Latency p95              | |
+------------------------------+
```

- One column: `grid-template-columns: minmax(0, 1fr)`, gap `--space-3`. Update charts is full width, as Show chart is on metrics.
- At 200% zoom on desktop the narrow layout applies.

### Panel card

- `<section class="panel" aria-labelledby="<h2 id>">`. 1 px `--color-border` border, `--radius`, padding `--space-3`, `--color-bg` background (so the series contrast table for `--color-bg` holds), inner gap `--space-3`.
- `<h2>` Panel title, `--text-base`, `--weight-bold`, `overflow-wrap: anywhere`. Without a title in the config, the heading is "{metric}, {aggregation label}", for example "http.server.request.duration, p95".
- Under it, the metrics chart region as is: unit hint, chart (`--chart-height`), readout, legend with checkboxes, "N more lines" details, "Show data as a table" details. Same uPlot options, series colours, dashes, 8-line cap, gaps and dots, formatting and theme redraw. A `ResizeObserver` per chart box.
- Notices and error panels inside a card use `<h3>`; the `.notice h2, .error-panel h2` rule must cover `h3` too.

## Panel states

| State | Inside the card | Focus |
|---|---|---|
| Waiting (queued behind other Panels) and loading | Text "Loading chart…" in `.status` style, not a live region. On a range change the previous chart stays at `opacity: 0.6`; the card has `aria-busy="true"`. | unchanged |
| Success | Chart region as on metrics | unchanged |
| Partial: more than 8 lines, gaps | As on metrics | unchanged |
| No data | Notice "No data" / "Nothing recorded for {metric} between {range}. Try a wider time range." | unchanged |
| Error (`400`, `500`, network, `503` after one retry) | Error panel with heading "Can't load this chart", the metrics error sentence for that response, and "Try again", which reruns this Panel only. No `role="alert"`: several failing cards would each interrupt. The page status line reports failures instead. | unchanged |
| `401` | Whole page goes to the sign-in view | token input |

A `400` that the metrics page maps to a field (wrong aggregation for the metric kind) shows in the panel as "The server refused the query: {error}. Fix this Panel in the config file." There is no field to point at.

## Page states

| State | What the user sees | Status line | Focus |
|---|---|---|---|
| Loading definitions | Nothing under the `<h1>` | "Loading dashboards…" | unchanged |
| List, some Dashboards | The list | "2 dashboards." / "1 dashboard." | unchanged |
| List, zero Dashboards | Notice "No dashboards yet" / "Dashboards are defined in the tinyobserve config file. See the commented example in deploy/config.example.toml, then restart tinyobserve." | empty | unchanged |
| Unknown `name` | Notice "Dashboard not found" / "No dashboard is named {name} in the config. It may have been renamed." plus the "All dashboards" link | empty | unchanged |
| Definitions failed | Error panel `role="alert"`, heading "Can't load the dashboards", the shared sentence for the response, "Try again" | "The dashboards did not load." | panel heading |
| Panels loading | Cards as above | "Loading 3 panels…" | unchanged |
| All Panels done | Cards | "3 panels, last 6 hours. Times are in Europe/Paris." (custom: "between {range}") | unchanged |
| Some Panels failed | Cards | "2 of 3 panels loaded. 1 did not load." | unchanged |
| Dashboard with zero Panels | Notice "No panels" / "This dashboard has no panels yet. Add one in the config file." | empty | unchanged |

The status line is written once when the last Panel finishes, not per Panel, so a screen reader hears one message. A new range aborts every Panel query still running.

Focus and disabled: README outline everywhere. Nothing is disabled; Update charts stays enabled during loading and restarts the load.

## Tokens

No new tokens. Used: `--color-bg` (card), `--color-border` (card border, list dividers), `--color-text`, `--color-text-muted` (counts, status, loading text), `--color-accent` (nav current, focus), `--color-danger` (error panels), `--color-series-1` to `-8`, `--color-grid`, `--text-base`, `--text-small`, `--text-title`, `--weight-bold`, `--space-2` to `--space-5`, `--radius`, `--target`, `--chart-height`, `--chart-line`, `--content-max`.

## Accessibility

- Focus order, list: Skip to results, nav links, Sign out, each Dashboard link.
- Focus order, Dashboard: Skip to results, nav links, Sign out, All dashboards, Time range, (From, To), Update charts, then per Panel in config order: legend checkboxes, more lines summary, data table summary, table scroll box, Try again (when shown).
- "Skip to results" moves focus to the status line, as on the other pages.
- One `<h1>` per view. Document title: "Dashboards · tinyobserve" for the list, "{title} · Dashboards · tinyobserve" for an open Dashboard. Panel titles are `<h2>`, so heading navigation jumps Panel to Panel.
- Each chart box is `role="img"` with the metrics summary, prefixed with the Panel title: "Request rate. Chart of http.server.request.duration, rate, by http.route, last 6 hours, 4 lines. Values are in the data table below." Canvases `aria-hidden`.
- Every element ID inside a card is unique (prefix with the Panel index), so `aria-labelledby`, `aria-describedby` and the legend labels resolve to the right card.
- Range changes on a preset select redraw at once. That updates content, not context, so it meets WCAG 3.2.2. Custom From and To apply on Update charts or Enter, so typing a date does not fire a query per keystroke.
- No horizontal scroll at 320 px or 200% zoom, with a 100-character Dashboard title, Panel title and group name. Only the data tables scroll inside their box.

## Copy

| Element | Text |
|---|---|
| Nav | Logs, Metrics, Traces, Dashboards |
| List heading (hidden) | Dashboards |
| List row count | 1 panel / 3 panels |
| Back link | All dashboards |
| Range button | Update charts |
| Panel loading | Loading chart… |
| Panel error heading | Can't load this chart |
| Page error heading | Can't load the dashboards |
| Retry | Try again |

All other copy is in the state tables above and on the metrics page. No em dash anywhere.

## Affected surfaces

Hints for the architect to verify:

- `telemetry-ui` `asset()`: `/dashboards` serving `INDEX`, and its test lists.
- `index.html`: the fourth nav link in every header, a `dashboards-view` shell (header, hidden or visible `<h1>`, status line, notice, error panel, empty list and grid containers). Panel cards are built with DOM calls, no `innerHTML`, no inline `style`.
- The always-loaded files are at 60,385 B of the 61,440 B budget, so there is about 1 KB left. Dashboard code and CSS most likely belong in a lazy-loaded `dashboards.js` and `dashboards.css` with their own cap, loaded like `traces.js`, plus `uplot.js`. The chart code in `app.js` (`draw()`, `showResult()`, legend `item()`, data table) works on one global `view`, `plot` and fixed IDs; it must take a Panel context to draw several charts. The architect decides where that shared code lives.
- `app.js`: `PAGE` and `TITLES` learn `dashboards`, `showView()` a fifth view, `updateNav()` skips the range on the Dashboards link.
- `README.md`: the Constraints paragraph (new per-page assets and budget), the nav component row, the feature spec list. `CONTEXT.md` per the issue.

## UI acceptance criteria

1. Every page header shows Logs, Metrics, Traces, Dashboards. On `/dashboards` the Dashboards link has `aria-current="page"`.
2. `/dashboards` lists the configured Dashboards in config order with their panel counts. With none, it shows the "No dashboards yet" notice naming `deploy/config.example.toml`.
3. Selecting a Dashboard opens `/dashboards?name=<name>&range=<default>`, shows its title as the `<h1>`, and one card per Panel in config order, each with the Panel title as `<h2>`.
4. Each card draws the chart of its Query over the range, with the metrics page legend, readout, 8-line cap and data table. The request step matches `autoStep()` for the range.
5. Changing the preset range reloads every Panel and updates `range` in the URL. A custom range applies on Update charts and writes `from` and `to`.
6. Reloading or opening the URL in a new tab shows the same Dashboard and range. An unknown `name` shows "Dashboard not found".
7. At most 2 Panel queries are in flight at once.
8. A Panel with no data shows the "No data" notice in its card; a failing Panel shows its error panel with Try again, which reruns only that Panel. Other Panels are unaffected. The status line reports "2 of 3 panels loaded. 1 did not load."
9. At 48rem and wider, Panels sit two per row; below it, one per row. No horizontal scroll at 320 px or 200% zoom.
10. Keyboard alone reaches every control in the focus order above with a visible outline. A screen reader hears one status message per load, not one per Panel, and no alert per failed Panel.
11. The asset tests pass: budget, no `innerHTML`, no inline style, no em dash, no external host.

## Dependencies

- Existing: README tokens and components, the metrics chart code and uPlot, `autoStep()`, `alignStart()`, the range field and its URL parameters, `post`, `failure`, `showSignin`, `setStatus`, `load()`.
- Must land with this story: the Dashboard definitions endpoint, the `/dashboards` asset route, the per-page asset files and their budget test.

## Open questions

1. Not blocking. The URL needs a stable ID per Dashboard. Proposed: a required `name` in the config, like Monitors, separate from the display `title`. The alternative, a slug of the title, breaks shared links when the title changes.
2. Not blocking. A Panel `title` in the config is assumed; without it the heading falls back to "{metric}, {aggregation}". Should `title` be required?
3. Not blocking. The default `range` is assumed to be one of the picker presets. A free duration like `2h` would need a new picker option.

## Out of scope

Reload, `value` Panels, thresholds, the Variable, auto-refresh, editing in the browser, a layout setting, and a link from a Panel to the metrics page with its Query filled in. The layout leaves room for a value tile row and a Variable control in the range row. The `logs` Panel is specified below (story #184).

## Logs Panel

Design for story #184, "Show the matching log lines on a Dashboard". A Panel of kind `logs` lists the newest log lines that match its Query, so the operator reads a service's recent errors next to the charts. It reuses the logs page row (`row()` in `app.js`, the `.logs` styles in `app.css`) as is, and the Panel card, queue and status line above. Anything not said here works as for a `timeseries` Panel.

Job: when I check a service on its Dashboard, I want to read its latest matching log lines next to its charts, so I see what went wrong without rebuilding the search on the logs page.

### What it needs from the API

- In the definitions response, the Panel carries the log Query fields of a log Monitor without `by` and `step_secs`. Proposed shape, for the architect to confirm:

```json
{"kind": "logs", "title": "timonier errors",
 "query": {"service": "timonier", "min_severity": "error", "text": "timeout", "attributes": {"http.route": "/api/orders"}}}
```

- Every query field is optional. `attributes` is an object of scalar values, like a `timeseries` Panel's, so the JSON type (string, number, boolean) survives.
- The Panel calls `POST /api/logs/search` with `start_unix_nano` and `end_unix_nano` from the Dashboard range (not aligned to a step), the non-empty query fields, and `limit: 20`. It never sends `cursor`.
- The Panel takes its turn in the two-at-a-time Panel queue like any other Panel. It needs neither uPlot, `charts.js` nor the units call.

### Flow

1. The Dashboard opens or its range changes. The logs Panel shows its loading state and waits for its turn in the queue.
2. The search returns. The Panel lists up to 20 lines, newest first.
3. The operator reads the rows and expands one to read the full message and attributes, as on the logs page.
4. The operator follows "Open in Logs". The logs page opens with the same service, minimum severity, text, attributes and range, and runs the search. There, "Load older logs" covers older lines. Back returns to the Dashboard with its range.

Exits: success (lines listed), empty (nothing matches in the range), partial (lines shown and older ones may match), blocked (search failed, or `401`).

### Layout

The Panel spans the whole grid row in both layouts: `.panel-logs { grid-column: 1 / -1 }`. A `timeseries` Panel before it that sat alone on the left keeps its row; the logs Panel starts a new row.

Wide (48rem and up):

```
+---------------------------------------------------------------------------+
| timonier errors                                              Open in Logs |
| ------------------------------------------------------------------------- |
| > 2026-12-02 14:03:27.512  ERROR  timonier  connection refused to db:54…  |
| > 2026-12-02 14:03:27.401  ERROR  timonier  retry budget exhausted        |
| v 2026-12-02 14:01:10.003  ERROR  timonier  job 42 failed                 |
|   +-------------------------------------------------------------------+   |
|   | full message, Log attributes, Resource attributes, Details        |   |
|   +-------------------------------------------------------------------+   |
| ...                                                       (up to 20 rows) |
| Older lines may match too. Open in Logs to see them.                      |
+---------------------------------------------------------------------------+
```

Narrow (below 48rem):

```
+------------------------------+
| timonier errors              |
| Open in Logs                 |
| ---------------------------- |
| > 14:03:27.512 ERROR timonier|
| connection refused to        |
| db:5432 after 3 attempts…    |
| ---------------------------- |
| ...                          |
| Older lines may match too.   |
| Open in Logs to see them.    |
+------------------------------+
```

- Card header: a flex row that wraps, `align-items: baseline`, `gap: var(--space-1) var(--space-3)`. The `<h2>` takes `flex: 1 1 auto` with `min-width: 0`. The link follows it, at the right edge in the wide layout, and wraps under the title when there is no room.
- The link "Open in Logs": a plain `<a>` styled like "All dashboards" (`--color-accent`, `--text-small`, underline on hover, `min-height: var(--target)`, `inline-flex`, `align-items: center`). It shows in every Panel state, so an empty or failed Panel still leads to the logs page.
- The list: `<ol class="logs">` as on the logs page. Inside the card the card padding (`--space-3`) is its only inset. Rows keep the logs page grid, wrapping and clamping in both layouts. The list gets a 1 px `--color-border` top line so it reads as separate from the header.
- The end note: `<p class="muted">`, `--text-small`, shown only when `next_cursor` is not `null` and at least one line is shown.

### Line row anatomy

One row per log, built by `row(log)` from `app.js`, with the logs page look and behavior:

1. Chevron, `aria-hidden`, "▸" closed and "▾" open, `--color-text-muted`.
2. Time, `<time datetime>` in local time: `YYYY-MM-DD HH:MM:SS.mmm` wide; `HH:MM:SS.mmm` narrow for today, `MM-DD HH:MM:SS.mmm` otherwise. `--font-mono`, `--text-small`, `--color-text-muted`.
3. Severity badge from `README.md`, text label always present.
4. Service, `--font-sans`, ellipsis; "(no service)" muted when absent.
5. Message, `--font-mono`, `--text-small`: one line with ellipsis wide, 3 lines clamped narrow; "(no message)" muted for a `null` body; compact JSON for other bodies.

The row is a `<summary>` in a `<details>`. Enter, Space or a click expands it to the full message and the three attribute groups. "Open trace" works when the line has a trace ID and carries the Dashboard range (it reads the same range field). One change for the Panel: the detail group headings ("Log attributes", "Resource attributes", "Details") are `<h3>` inside a Panel, because the Panel title is the `<h2>`. On the logs page they stay `<h2>`.

Lines come newest first, as the API returns them, 20 at most. There is no "Load older logs" button and no line count.

### Link to the logs page

The href is `/` plus the logs page URL parameters that `readUrl()` already restores:

| Panel value | Parameter |
|---|---|
| Dashboard range | `range`, plus `from` and `to` for custom (`rangeParams()`) |
| `service` | `service` |
| `min_severity` | `severity` (same values, `trace` to `fatal`) |
| `text` | `text` |
| each attribute | one `attr` per key, `key=value` |

Each `attr` value is written so the logs page reads back the same JSON type (see `typed()`): numbers and booleans as is (`http.status_code=500`, `ok=true`); a string in double quotes when it would otherwise read as a number or boolean, or when it already starts and ends with a quote (`code="500"`); any other string as is (`http.route=/api/orders`). Unset query fields add no parameter.

The href is set when the card is built and rewritten on every range change, so it always matches what the Panel shows. It opens in the same tab. Back returns to the Dashboard URL, which restores the range.

### States

| State | Inside the card | Focus |
|---|---|---|
| Waiting and loading | "Loading logs…" in `.status` style, not a live region. On a range change the previous list stays at `opacity: 0.6` and the card has `aria-busy="true"`. | unchanged |
| Success | The list. No end note when `next_cursor` is `null`. | unchanged |
| Partial (older lines may match) | The list and the end note | unchanged |
| Empty (zero lines, even if `next_cursor` is set) | Notice "No logs found" / "Nothing matches between {range}. Try a wider time range." with `between()`. No end note. | unchanged |
| Error (`500`, `503` after one retry, network) | The list is cleared. Error panel "Can't load these logs", the logs page sentence for the response (`failure()`), "Try again", which reruns this Panel only. No `role="alert"`, as for charts. | unchanged; after Try again, the Panel `<h2>`, as for charts |
| Error `400` | Same panel with "The server refused the search: {error}. Fix this Panel in the config file." | as above |
| `401` | Whole page goes to the sign-in view | token input |
| Focus | README outline on the link, each row `<summary>` (wraps the whole row) and Try again | |
| Disabled | Nothing is disabled | |

A range change replaces the list, so open rows close. The page status line is unchanged: a logs Panel counts as one Panel in "3 panels, last 6 hours." and "2 of 3 panels loaded. 1 did not load."

### Accessibility

- `<section class="panel panel-logs" aria-labelledby="panel-{i}-title">`, as other Panels. IDs inside the card carry the Panel index prefix.
- The list has `aria-label="Log lines, newest first"`. The section name gives the context.
- The link's accessible name is "Open in Logs", with `aria-describedby="panel-{i}-title"` so a links list tells two logs Panels apart.
- Focus order inside the card: Open in Logs, each row in order, Try again (when shown). Content inside an open row is not focusable, except "Open trace".
- Severity keeps its text label; color is never the only cue. Text sits on `--color-bg` (closed row) or `--color-surface` (open or hovered row); every pair is in the README contrast table and passes in both themes.
- The link and every row are at least `--target` (44 px) high.
- No horizontal scroll at 320 px or 200% zoom, including a 10 KB single-line message, a long service name and a 100-character Panel title.

### Copy

| Element | Text |
|---|---|
| Heading without a config `title` | "Logs from {service}" when `service` is set, otherwise "Logs" |
| Link | Open in Logs |
| Loading | Loading logs… |
| Empty heading | No logs found |
| Empty text | Nothing matches between {range}. Try a wider time range. |
| End note | Older lines may match too. Open in Logs to see them. |
| Error heading | Can't load these logs |
| Error sentences | The logs page "Error copy" table; `400` as in States |
| Retry | Try again |

No em dash anywhere.

### Tokens

No new tokens. Used: `--color-bg`, `--color-surface` (open or hovered row), `--color-border` (card, list top line, row dividers), `--color-text`, `--color-text-muted` (time, chevron, end note, loading), `--color-accent` (link, focus), `--color-danger` (error panel), the severity tokens, `--font-mono`, `--font-sans`, `--text-small`, `--text-base`, `--weight-bold`, `--space-1` to `--space-3`, `--radius`, `--target`, `--focus-width`.

### Affected surfaces

Hints for the architect to verify:

- `telemetry` `Panel` enum: a `Logs` variant with an optional `title` and the log query fields (no `by`, no `step_secs`). `validate_dashboards` matches `Panel` irrefutably and must learn the new kind; #183 adds `value` in parallel, so the second to merge resolves that match.
- `dashboards.js`: a `logs` entry in `KINDS`; `buildCard()` takes per-kind copy (loading text, empty and error headings) instead of the chart strings, and for `logs` adds the header link, the list, the end note and the `panel-logs` class; `reload()` rewrites the link hrefs; `heading()` learns the logs fallback.
- `app.js`: `row()` is reused. `group()` (or `details()`) takes the heading level so Panel rows use `<h3>`. `row()` also adds services to the logs page suggestions; that side effect is harmless.
- `dashboards.css`: `.panel-logs`, the card header row, the link (can share the `.dashboard-back` rule), the list top line, and `.panel[aria-busy="true"] .logs` for the dimmed list.
- `deploy/config.example.toml`, and `CONTEXT.md` ("Only `timeseries` is built").
- Budgets: `dashboards.js` with `dashboards.css` stay under 24 KiB (14,220 B today); any `app.js` change counts against the always-loaded 60 KB.

### UI acceptance criteria

1. A `logs` Panel spans the full grid width in both layouts, with its title as `<h2>` and "Open in Logs" next to it.
2. It lists at most 20 lines matching its service, minimum severity, text and attributes inside the Dashboard range, newest first. The request body has `limit: 20` and no `cursor`.
3. Each row looks like a logs page row (time, severity label, service, message) and expands to the same details, with `<h3>` group headings.
4. With zero matches the card shows "No logs found" and the real range. A failing search shows "Can't load these logs" with Try again, which reruns only this Panel.
5. The end note shows when `next_cursor` is not `null` and lines are shown; otherwise it does not. There is no load button and no count.
6. "Open in Logs" opens `/` with `range` (and `from`, `to`), `service`, `severity`, `text` and one `attr` per attribute. The logs page form shows those values and its first results are the Panel's lines. A string attribute that looks like a number keeps its quotes and still matches.
7. Changing the Dashboard range reloads the Panel and updates the link's range.
8. Keyboard alone reaches the link, each row and Try again with a visible outline. No horizontal scroll at 320 px or 200% zoom with a 10 KB message.
9. The asset tests pass: budgets, no `innerHTML`, no inline style, no em dash, no external host.

### Dependencies

Existing: `row()`, `between()`, `failure()`, `errorMessage()`, `rangeParams()`, `readUrl()`, `typed()`, `post()`, the `.logs` and `.sev` styles, the Panel card, queue and status line. Must land with this story: the `logs` Panel kind in the config and in the definitions response.

### Open questions

1. Not blocking. The limit of 20 is a design default: 20 rows of 44 px fill about one laptop screen. Change it if the operator wants more.
2. Not blocking. An attribute key that contains `=`, or a string value with leading or trailing spaces, cannot round-trip through the logs page `attr` format. The Panel itself still filters on it; only its link loses that filter. Fix it in `readUrl()` if it ever matters.
