# Metrics page

Design spec for story #15, "Chart a metric in the web page". It uses the tokens, components and rules in `README.md` and reuses the sign-in, header, filter form, status line, notice and error panel of `logs-page.md`. Anything not said here works as on the logs page.

## Job

When a service in my homelab looks slow or busy, I want to chart one of its metrics over the same time range I was reading logs for, so I can see when it changed and for which route, host or service.

## What the API gives us

- `POST /api/metrics/query`: `name`, `start_unix_nano`, `end_unix_nano`, `step_nanos`, `aggregation` (`sum`, `avg`, `min`, `max`, `last`, `rate`, `p50`, `p95`, `p99`, or `{"quantile": q}` with `q` from 0 to 1; the three `p` names are shortcuts for 0.5, 0.95 and 0.99), optional `attributes` (exact match on point or resource attributes) and `by` (attribute keys). The answer is `timestamps_unix_nano` (step starts, decimal strings) and `groups` (`labels`, `values` with `null` for a step without data). Groups with no value at all are left out.
- Limits, all `400` with `{"error"}`: range over 31 days, more than 1000 steps, more than 100 groups, more than 10000 series, memory, points read. A kind mismatch is also `400`: `rate needs a sum metric`, `quantiles need a histogram metric or a summary`, `histograms support only quantiles`, `summaries support only quantiles, avg and rate`.
- `503` with `Retry-After: 1` and `query timed out`, `too many requests in flight` or `storage is not available`. `500` with `search failed`. `401` when signed out.
- `rate` does not prorate: an increase counts in the step of the later point, so a step shorter than the collection interval gives `null` steps next to high ones.
- `POST /api/metrics/names`: range in, `{"names": [...], "truncated": bool}` out, at most 1000, day-file granularity.

### `/names` must be extended with kind and unit

The page needs the metric kind to offer only the aggregations that work, and the unit to label the axis. `/names` returns names only today, but the `series` table already stores `unit`, `kind` and `monotonic` for every series (`METRICS_SCHEMA` in `telemetry-sqlite`). The change is a wider `SELECT DISTINCT` in `metric_names` and a new response shape:

```json
{
  "metrics": [
    {"name": "http.server.request.duration", "kind": "histogram", "unit": "s"},
    {"name": "process.cpu.time", "kind": "counter", "unit": "s"}
  ],
  "truncated": false
}
```

- `kind` is `gauge`, `counter` (monotonic Sum), `updowncounter` (Sum that is not monotonic), `histogram` or `summary`. Temporality is not exposed: the page does not need it.
- One entry per distinct (name, kind, unit), sorted by name. A name stored with two kinds or units appears twice. The 1000 cap counts entries.
- This replaces `names`. The only consumers are this page and `docs/install.md`, both changed in this story. See open decision 1.

## Flow

1. The operator follows the "Metrics" link in the header, or opens `/metrics` directly. Signed out, they see the sign-in view and land on the metrics view after signing in.
2. The page reads the URL. The time range comes from the same `range`, `from` and `to` parameters as the logs page, so the range carries over.
3. The page loads metric names for the range into the Metric suggestions.
4. Decision: the URL has a `name`. Yes: the chart runs at once (step 6). No: the "Pick a metric" notice shows and the operator fills the form.
5. The operator types or picks a metric. The aggregation list narrows to what that kind supports and preselects its default. They may set Step, Group by and attribute filters, then select "Show chart".
6. The page checks the form, sends the query, and draws the chart, the legend and the status line. The URL is updated.
7. Exits:
   - Success: lines drawn, status gives the line and step count.
   - Partial: more than 8 groups (8 drawn, the rest in the legend, off), or names truncated, or some steps `null` (gaps).
   - Empty: no group has data in the range.
   - Blocked: a field error (client check, or a `400` mapped to a field), an error panel (`400` not mapped, `503` after one retry, `500`, network), or the sign-in view (`401`).
8. The "Logs" link in the header goes back to the logs page with the same time range.

## Navigation and the shared time range

- The metrics page lives at `/metrics`, served with the same `index.html` as `/`. The script picks the view from `location.pathname`. A path keeps bookmarks readable and needs one more entry in the asset allowlist.
- The header gets a `<nav aria-label="Pages">` with two plain links, "Logs" (`/`) and "Metrics" (`/metrics`). Following one is a normal page load, so Back, Forward, reload and "open in new tab" work with no history code.
- The time range is carried in the URL query string, with the parameter names the logs page already writes: `range` (`15m`, `1h`, `6h`, `24h`, `7d`, `31d`, `custom`), and `from` and `to` for custom. Each page keeps the `href` of the other page's link set to `<path>?range=…[&from=…&to=…]`, refreshed when the time range fields change and on load.
- Why the URL and not `sessionStorage` or the hash: the logs page already restores its range from the query string, so no new mechanism is needed. A URL also survives reload, bookmarks and new tabs, and it shows the operator what is shared. `sessionStorage` is per tab and invisible, and the hash is free but would be a second format next to the query string.
- Only the time range is shared. The other filters of a page are not carried, so going Logs to Metrics to Logs keeps the range but resets the logs filters to their defaults. See open decision 3.
- A relative range stays relative: `range=1h` is "the last hour" at the moment the other page runs its query.

## Layout

### Header (both pages)

```
wide:   | tinyobserve   Logs   Metrics                          [Sign out] |
narrow: | tinyobserve                [Sign out] |
        | Logs   Metrics                        |
```

- Brand, then the nav, then Sign out pushed right. In the narrow layout the nav wraps to its own row (`flex-wrap: wrap`, nav `order: 1; flex-basis: 100%`), because brand, two links and Sign out do not fit in 320 px.
- Nav links: `min-height: var(--target)`, inline-flex, padding `0 var(--space-3)`, `--color-text`, no underline. The current page link has `aria-current="page"`, `--weight-bold` and a 2 px bottom border in `--color-accent`. Weight and the border are the non-colour cue. Hover adds the same bottom border in `--color-border`.
- The visible page name now comes from the current nav link, so each view's `<h1>` ("Logs", "Metrics") moves to the top of `<main>` with `.visually-hidden`. It keeps `tabindex="-1"` for focus after sign-in. This changes the logs page header too.

### Metrics view, wide (48rem and up)

```
+---------------------------------------------------------------------------+
| tinyobserve   Logs   Metrics                                  [Sign out]  |
+---------------------------------------------------------------------------+
| Time range     Metric                        Aggregation   Step           |
| [Last 1 hour v][http.server.request.duration][p95       v][Auto (1 min) v]|
| Group by                                                                  |
| [http.route                ]                                [Show chart]  |
| > More filters                                                            |
|                                                                           |
| 4 lines, 60 steps of 1 minute. Times are in Europe/Paris.     status line |
|                                                                           |
| s                                                                         |
| 1.2 |        ___/\                                                        |
| 0.8 |   ____/     \______         ___                                     |  chart
| 0.4 |__/                 \____   /   \_____                               |
|   0 +-------------------------------------------------------------        |
|      13:10    13:20    13:30    13:40    13:50    14:00                   |
|                                                                           |
| At 13:42                                                    readout line  |
| [x] ---- http.route=/api/orders                    1.18 s                 |  legend
| [x] - -  http.route=/api/users                     0.42 s                 |
| [x] .... http.route=/health                        no value               |
| [x] ---- http.route=/metrics                       0.01 s                 |
|                                                                           |
| > Show data as a table                                                    |
+---------------------------------------------------------------------------+
```

- Form: same flex-wrap row as the logs filters, gap `--space-4`, fields aligned on their bottom edge. Widths: Time range `12rem`, Metric `flex: 1 1 16rem`, Aggregation `10rem`, Step `12rem`, Group by `flex: 1 1 12rem`. Show chart is the primary button at the end of the row. Custom From and To get their own full row under it, as on the logs page. More filters is a `<details>` on the last row.
- On tablet widths (48rem to about 70rem) the row wraps into two or three lines. That is expected; field order stays the same.
- Chart: full main-column width, height `--chart-height`. No border, `--color-bg` behind the plot.
- Readout line: `--text-small`, `--color-text-muted`, above the legend. "At 13:42" while the cursor is on the chart, "Latest values" otherwise.
- Legend: a `<ul>` with one `<li>` per drawn line. Each item is a label holding a checkbox, a 24 px wide line sample (the series colour and dash), the group name in `--font-mono` `--text-small`, and the value right-aligned. Item `min-height: var(--target)`, gap `--space-2`.
- When more than 8 groups came back, a `<details>` under the legend, styled like More filters, holds the other groups as the same kind of item, unchecked, with no colour sample until checked.
- "Show data as a table" is a `<details>` after the legend.

### Metrics view, narrow (below 48rem)

```
+------------------------------+
| tinyobserve       [Sign out] |
| Logs   Metrics               |
+------------------------------+
| Time range                   |
| [Last 1 hour             v]  |
| Metric                       |
| [http.server.request.dur…  ] |
| Aggregation                  |
| [p95                     v]  |
| Step                         |
| [Auto (1 minute)         v]  |
| Group by                     |
| [http.route               ]  |
| > More filters               |
| [        Show chart        ] |
|                              |
| 4 lines, 60 steps of 1 min…  |
| s                            |
| 1.2|     /\                  |
| 0.6|  __/  \___   _          |  chart, --chart-height
|   0+-----------------------  |
|    13:15   13:30   13:45     |
| Latest values                |
| [x] ---- /api/orders         |
|          1.18 s              |
| [x] - -  /api/users          |
|          0.42 s              |
| > Show data as a table       |
+------------------------------+
```

- Fields stack full width, gap `--space-3`. Show chart is full width at the end, as Search is on logs.
- The chart is full width and `--chart-height` tall (15rem in narrow, 20rem in wide). uPlot picks fewer ticks when space is short. A `ResizeObserver` on the chart box calls `setSize` so rotation and zoom redraw.
- Legend items wrap: line sample and group name on line 1, value on line 2, indented under the name. Group names wrap with `overflow-wrap: anywhere`.
- The data table sits in a scroll box (`overflow-x: auto`) so a wide table scrolls inside itself and the page never scrolls sideways. Data tables are allowed to scroll in two directions under WCAG 1.4.10.
- At 200% zoom on desktop the narrow layout applies, as on the logs page.

## Fields

| Field | Control | Maps to | Notes |
|---|---|---|---|
| Time range | Same `<select>` as logs: Last 15 minutes, Last 1 hour (default), Last 6 hours, Last 24 hours, Last 7 days, Last 31 days, Custom | `start_unix_nano`, `end_unix_nano` | Shared through the URL. Custom shows From and To, same checks as logs. |
| Metric | `<input type="text" list="metric-names" autocomplete="off" spellcheck="false">` with a `<datalist>` | `name` | Required. Suggestions from `/names` for the current range, reloaded when the range changes. A typed name that is not in the list is allowed, because the list can be truncated. Trimmed. |
| Aggregation | `<select>` | `aggregation` | Options depend on the kind, see below. When the metric changes and the current choice is not valid for the new kind, it resets to that kind's default. |
| Quantile | `<input type="number" min="0" max="1" step="any" inputmode="decimal">` | `aggregation` as `{"quantile": q}` | Hidden unless Aggregation is Other quantile, and then placed after it, `7rem` wide. Required there: blank or outside 0 to 1 shows "Error: Enter a quantile from 0 to 1, for example 0.75." under it. The error clears when another aggregation is picked. |
| Step | `<select>`: Auto (default, label shows the value it picked), 10 seconds, 30 seconds, 1 minute, 5 minutes, 15 minutes, 1 hour, 6 hours, 1 day | `step_nanos` | See "Step". |
| Group by | `<input type="text" autocomplete="off" spellcheck="false">` | `by` | Comma-separated attribute keys, trimmed, empty items dropped. Empty sends nothing (one line). No suggestions: no endpoint lists attribute keys. |
| Attributes (in More filters) | Same textarea and parser as logs (`parseAttrs`) | `attributes` | Same hint, plus the example `service.name=api`, because a service filter is an attribute filter here. |

There is no separate Service field: `attributes` matches resource attributes, so `service.name=api` covers it with one control less.

### Aggregations by kind

| Kind | Offered, in order (default first) |
|---|---|
| `gauge` | Average, Min, Max, Last value, Sum |
| `counter` | Rate per second, Last value |
| `updowncounter` | Last value, Average, Min, Max, Sum, Rate per second |
| `histogram` | p95, p50 (median), p99, Other quantile |
| `summary` | p95, p50 (median), p99, Other quantile, Average, Rate per second |
| unknown (typed name not in the list, or one name with several kinds) | all ten, default Average |

Option values are the API names (`avg`, `min`, `max`, `last`, `sum`, `rate`, `p50`, `p95`, `p99`), and `quantile` for Other quantile, which sends `{"quantile": q}`.

### Step

- Auto picks the smallest step from this ladder that is at least `max(60 s, range / 200)`: 1 m, 2 m, 5 m, 10 m, 15 m, 30 m, 1 h, 2 h, 3 h, 6 h, 12 h, 1 d. Examples: 15 minutes and 1 hour give 1 minute, 6 hours gives 2 minutes, 24 hours gives 10 minutes, 7 days gives 1 hour, 31 days gives 6 hours. That is 15 to 180 points, far under the 1000-step limit.
- The 60 s floor exists because `rate` needs a step at least as long as the collection interval. OpenTelemetry SDKs export every 60 s by default. An operator with a faster interval can pick 10 or 30 seconds by hand.
- The Auto option label updates with the range: "Auto (1 minute)".
- Alignment: the start is rounded down to a multiple of the step, so ticks fall on round times. For the 31-day preset (and any custom range where rounding down would pass 31 days) it is rounded up instead. The end stays at "now" or the custom To, so the last step can be partial.
- In the readout and the table, the last step is marked "(in progress)" when its full width reaches past the end of the range, because a partial step can read low, especially for `rate`.

## Chart

### Library: uPlot 1.6.32, MIT

- Package `uplot` 1.6.32 (latest release), MIT licence, copyright Leon Sorokin. Vendor `dist/uPlot.iife.min.js` as `crates/telemetry-ui/assets/uplot.js`, served at `/uplot.js`, injected by `metrics.js` (which `app.js` loads on `/metrics` only), after the first successful query that returns data. There is no script tag in `index.html`.
- Size measured from the npm tarball: 51,081 bytes minified, 22,021 bytes gzip. Its CSS file (1,857 bytes) is not shipped: about 10 of its rules are needed (positioning of `.u-wrap`, `.u-over`, `.u-under`, `.u-axis`, canvas, cursor lines, `.u-off`), and they go into `app.css` with tokens instead of raw colours.
- Why uPlot: it draws time series on canvas, keeps `null` as a gap by default, has a cursor with per-series values, handles thousands of points, has no dependencies, and is the smallest maintained library that does this. The bundle uses no HTML parsing sink (`innerHTML`, `eval` and the rest of the `script_uses_no_html_parsing_sink` list are absent) and only sets styles through the CSSOM, which the asset CSP allows.
- Two existing tests must be adapted:
  - `assets_reference_no_external_host`: the file's first line is the banner `/*! https://github.com/leeoniya/uPlot (v1.6.32) */`, the only `https:` in the bundle. Replace that line with a comment holding "uPlot 1.6.32" and the MIT copyright and permission notice (the licence requires it in copies). Keep the rest byte for byte.
  - `assets_stay_within_budget` (60 KiB for the always-loaded files): keep it for the project's own files, raised to fit this story, and add a separate size check on `uplot.js` (under 56 KB) so an accidental swap is caught.
- Whole UI today on a Metrics page with a chart: 47,223 B always loaded, 15,188 B `metrics.js`, 8,846 B `charts.js` and 52,120 B `uplot.js`, 123,377 B in all. Assets are served uncompressed with `Cache-Control: no-cache`. That is acceptable over loopback, an SSH tunnel or a LAN.
- Alternative considered: a hand-written SVG chart in `app.js`, about 6 to 10 KB. It would need its own time ticks, number ticks, cursor, resize and gap handling, which is the code uPlot already tests. Rejected for this story; reconsider only if the budget becomes a hard limit. See open decision 2.

### Configuration

- Time axis in local time (uPlot default), timestamps converted from nanosecond strings to seconds. Y axis title is the unit (see "Units"), drawn at the top left.
- Y range: from 0 when every value is 0 or more, otherwise uPlot's auto range. This avoids small changes looking large.
- uPlot's own legend is off (`legend: { show: false }`); the page draws its own HTML legend. Drag to zoom is off (`cursor.drag.x: false`); the time range field is the one way to change the range.
- Lines 2 CSS px wide (`--chart-line`). Points are hidden except for a value whose neighbours on both sides are `null` or missing: it gets a 5 px dot, otherwise it would not show at all.
- Gaps: `null` steps break the line (`spanGaps: false`, the default). Nothing is interpolated or drawn as 0.
- Canvas colours and fonts cannot read CSS custom properties, so the script reads the computed values of the tokens below when it builds the chart and rebuilds the chart when `(prefers-color-scheme: dark)` changes. Axis text uses `--text-small` in px and `--font-sans`.

### Units

- `unit` from `/names`. Empty or `1` shows no unit. A curly-brace annotation like `{requests}` shows as `requests`. Anything else shows as is (`s`, `ms`, `By`).
- With `rate`, `/s` is appended: `requests/s`, `By/s`, or `per second` when there is no unit. A summary rate counts observations, so it always shows `per second`, never `s/s`.
- Values in the legend, readout and table: 3 significant digits, with `k`, `M`, `G` above 10,000, then the unit: `1.18 s`, `12.4 k requests/s`.

### Groups, colours and the 8-line cap

- Group name: the labels joined as `key=value` with ", ", keys in API order (sorted). A `null` label shows as `key=(none)`. A non-string label shows as its JSON. Without `by`, the one group is named after the metric.
- Groups are sorted by their highest value, descending, ties in API order. The first 8 are drawn and checked in the legend. The rest go in the "N more lines" list, unchecked.
- Each drawn line takes a free slot 1 to 8. A slot gives a colour and a dash pattern, so neighbours differ by more than colour:

| Slot | Token | Light | Dark | Dash |
|---|---|---|---|---|
| 1 | `--color-series-1` | `#0b57d0` | `#8ab4f8` | solid |
| 2 | `--color-series-2` | `#b45309` | `#f0b45a` | dashed `[8, 4]` |
| 3 | `--color-series-3` | `#0f766e` | `#2dd4bf` | dotted `[2, 4]` |
| 4 | `--color-series-4` | `#a21caf` | `#f0abfc` | solid |
| 5 | `--color-series-5` | `#6d28d9` | `#c4b5fd` | dashed |
| 6 | `--color-series-6` | `#4d7c0f` | `#a3e635` | dotted |
| 7 | `--color-series-7` | `#b91c1c` | `#ff8a80` | solid |
| 8 | `--color-series-8` | `#57534e` | `#d6d3d1` | dashed |

Measured contrast against `--color-bg` / `--color-surface`:

| Slot | Light | Dark |
|---|---|---|
| 1 | 6.4 / 5.8 | 8.7 / 7.7 |
| 2 | 5.0 / 4.6 | 10.0 / 8.8 |
| 3 | 5.5 / 5.0 | 9.9 / 8.8 |
| 4 | 6.3 / 5.7 | 10.5 / 9.3 |
| 5 | 7.1 / 6.5 | 10.0 / 8.8 |
| 6 | 5.0 / 4.5 | 12.2 / 10.8 |
| 7 | 6.5 / 5.9 | 8.1 / 7.1 |
| 8 | 7.6 / 6.9 | 12.4 / 11.0 |

Every colour passes 3:1 for graphics and 4.5:1 for text, so the legend can print the value in the series colour if wanted. Red is slot 7 so it rarely shows and is not read as "error".

- Checking a group in the "more" list when 8 are already drawn does not check it. The status line says "Up to 8 lines at once. Uncheck one first." The checkbox is never disabled (README: avoid disabled controls).
- Unchecking frees the slot. The next checked group takes the lowest free slot.
- Non-colour cues: the dash pattern, the group name in the legend next to its value, the readout, and the data table. Colour is never the only way to tell lines apart.

### Hover and the readout

- Moving a pointer over the chart (or tapping it on touch) moves uPlot's cursor to the nearest step. A vertical line in `--color-border` marks it, and a dot in the series colour marks each drawn value.
- The readout line says "At 13:42" (date added when the range spans more than one day: "At 11-28 13:42"), and each legend item shows its value at that step, or "no value" for a `null`.
- When the pointer leaves, the readout says "Latest values" and each legend item shows its last non-null value.
- There is no floating tooltip: it would cover the lines on a phone, and the legend already holds one value per line.
- The readout and legend values are not live regions, so hovering does not flood a screen reader.

### Data table

- `<details class="data-table">` with summary "Show data as a table". The table is built when the details opens and rebuilt on each new result while it is open.
- `<table>` with `<caption>` (same text as the chart's accessible name), a "Time" column (`<th scope="row">`, local time, "(in progress)" on a partial last step), then one column per drawn line (`<th scope="col">` with the group name). At most 8 value columns and 1000 rows.
- A `null` cell shows "no value" in `--color-text-muted`.
- Cells in `--font-mono` `--text-small`, numbers right-aligned. The scroll box is `role="region"`, `aria-label="Data table"`, `tabindex="0"` so keyboard users can scroll it.

## Tokens

New tokens, added to `README.md` before use:

| Token | Light | Dark | Use |
|---|---|---|---|
| `--color-series-1` to `--color-series-8` | see table above | see table above | Chart lines, legend line samples |
| `--color-grid` | `#d9dce1` | `#30343c` | Chart grid lines (decorative, 1.4:1 and 1.5:1 on bg, exempt from contrast) |
| `--chart-height` | `15rem`, `20rem` from `48rem` up | same | Plot height |
| `--chart-line` | `2px` | same | Line width |

Existing tokens used: `--color-bg` (plot background), `--color-text-muted` (axis labels, readout, "no value"), `--color-border` (axis lines, cursor line, table row lines), `--color-accent` (current nav link border, focus), `--font-mono`, `--font-sans`, `--text-small`, `--space-1` to `--space-5`, `--radius`, `--target`.

## States

| State | What the user sees | Status line | Focus |
|---|---|---|---|
| Signed out | Sign-in view, then the metrics view after sign-in | none | token input, then the `<h1>` |
| No metric picked (first visit, no `name` in URL) | Notice: "Pick a metric" / "Choose a metric and select Show chart." No chart, legend or table. | empty | unchanged |
| No metric stored in the range (`/names` returned none) | The same notice with the text "No metrics were stored in this time range. Check that the collector sends metrics, or pick a wider range." | empty | unchanged |
| Names truncated | Hint under Metric: "Showing the first 1,000 names. Type the full name if yours is missing." | | |
| Names failed (any error) | Hint under Metric: "Suggestions are not available right now. You can still type a metric name." No panel: the chart still works. `401` goes to sign-in. | | |
| Loading | Previous chart, legend and table stay, at `opacity: 0.6`, region `aria-busy="true"`. Show chart stays enabled; a second submit aborts the first request, as on logs. | "Loading chart…" | unchanged |
| Success | Chart, readout "Latest values", legend, table toggle | "4 lines, 60 steps of 1 minute. Times are in Europe/Paris." (1 line: "1 line, …") | unchanged |
| Partial: more than 8 groups | 8 lines, the rest in "15 more lines" | "Showing 8 of 23 lines, 60 steps of 1 minute. Times are in Europe/Paris." | unchanged |
| Partial: gaps | Lines break at `null` steps, isolated values as dots, "no value" in legend and table | as success | |
| No data in range (`groups` empty) | Notice "No data" / "Nothing recorded for http.server.request.duration between 13:05 and 14:05 today. Try a wider time range or remove a filter." Chart, legend and table removed. Range text built as on the logs page. | "No data found." | unchanged |
| Client check failed | Field error under the field, `aria-invalid`, no request | unchanged | first invalid field |
| `400` mapped to a field | Field error, see "Error copy" | "The chart did not load." | that field |
| `400` other, `500`, network | Error panel with heading "Can't load the chart", the sentence, and "Try again". Chart, legend and table removed. | "The chart did not load." | panel heading |
| `503` | Retried once after `Retry-After` (at most 5 s, the logs `post` helper). If it fails again, the error panel with the busy sentence. | "Loading chart…" during the retry | panel heading |
| `401` | Sign-in view with "Your session has ended. Enter the token again." | | token input |

Focus and disabled: every control has the README focus outline. Nothing is disabled. Legend checkboxes use the native checkbox with `accent-color: var(--color-accent)`.

## Error copy

Client checks:

| Check | Field | Message |
|---|---|---|
| Metric empty | Metric | "Error: Enter a metric name." |
| Range checks | From, To | Same messages as logs |
| Step gives more than 1000 steps for the range | Step | "Error: This step gives more than 1,000 points for this range. Pick a larger step." |
| Attribute line without `=` | Attributes | Same message as logs |

Server `400` messages mapped to a field (match by substring of `error`):

| `error` contains | Field | Message |
|---|---|---|
| `needs a sum metric`, `need a histogram metric`, `support only quantiles`, `quantile, it has`, `mixes summaries` | Aggregation | "Error: This metric can't use this aggregation (server said: {error}). Pick another one." |
| `too many steps` | Step | "Error: Too many points. Pick a larger step." |
| `too many groups` | Group by | "Error: More than 100 groups. Remove a key or add an attribute filter." |

Any other `400`: panel, "The server refused the query: {error}." The server texts for series, memory and points already say what to narrow.

`503`: `query timed out` gives "The query took too long. Try a shorter time range, a larger step or a filter." `too many requests in flight` and `storage is not available` reuse the logs sentences. `500` and unknown: "The server could not run the query. Check the tinyobserve logs, then try again." Network: the logs `NETWORK_ERROR` sentence.

## URL state

After each successful chart, `history.replaceState` writes `range`, `from`, `to` (shared with logs), `name`, `agg`, `quantile` (only when `agg` is `quantile`, the text as typed), `step` (only when not Auto, in seconds), `by` (the comma-separated text), and one `attr` per attribute line, or `qattr` when the line starts with a double quote (a quoted key, as on logs). Unknown or invalid values fall back to the defaults without an error, as on logs. The nav links are refreshed at the same time.

## Accessibility

- Focus order: Skip to results, Logs, Metrics, Sign out, Time range, (From, To), Metric, Aggregation, (Quantile), Step, Group by, More filters, (Attributes), Show chart, each legend checkbox, the "more lines" summary and its checkboxes, "Show data as a table", the table scroll box. "Skip to results" moves focus to the status line.
- `<h1>` "Metrics" (visually hidden), document title "Metrics · tinyobserve". Logs keeps "Logs · tinyobserve".
- The chart box is `role="img"` with an `aria-label` that summarises it: "Chart of http.server.request.duration, p95, by http.route, last 1 hour, 4 lines. Values are in the data table below." The canvases inside are `aria-hidden="true"`. The pointer cursor is a visual extra; the keyboard and screen-reader path to the values is the legend (latest value per line) and the data table.
- Legend checkboxes: the label is the group name, and the value is in the label too ("http.route=/health, 0.25 s"), so a screen reader reads both. The line sample is `aria-hidden`.
- The status line is the only `role="status"` region besides the tags summary (see "Tags of the picked metric"). Error panels use `role="alert"`.
- Metric field hint: none by default. The truncation or failure hint attaches through `aria-describedby`.
- Step hint (shown only when the aggregation is Rate per second): "Use a step at least as long as the collection interval, often 1 minute." Linked with `aria-describedby`.
- Touch targets: nav links, checkboxes' labels, summaries and buttons are at least `--target` high.
- At 320 px and at 200% zoom nothing scrolls sideways except inside the table scroll box.

## Copy

| Element | Text |
|---|---|
| Nav | Logs, Metrics |
| Heading (hidden) | Metrics |
| Field labels | Time range, From, To, Metric, Aggregation, Quantile, Step, Group by, Attributes |
| Group by hint | Attribute keys separated by commas, for example http.route, service.name. The chart draws one line per combination of values. |
| Attributes hint | One key=value per line, for example service.name=api. Put a value in quotes to match it as text. Quote a key that contains =, for example "flag=checkout.v2"=on. |
| Aggregation options | Average, Min, Max, Last value, Sum, Rate per second, p50 (median), p95, p99, Other quantile |
| Step options | Auto (1 minute), 10 seconds, 30 seconds, 1 minute, 5 minutes, 15 minutes, 1 hour, 6 hours, 1 day |
| Button | Show chart |
| Readout | At 13:42 / Latest values |
| More lines summary | 15 more lines |
| Table toggle | Show data as a table |
| Missing value | no value |
| Partial step | (in progress) |
| Error panel heading | Can't load the chart |
| Retry | Try again |

All other copy is in the tables above.

## Affected surfaces

Hints for the architect to verify:

- `telemetry-sqlite` `metric_names` and the names port in `telemetry`: return name, kind, monotonic and unit. `telemetry-api` `encode_names`: the new `metrics` shape. `docs/install.md`: the names response.
- `telemetry-ui`: new `assets/uplot.js`, `asset()` entries for `/uplot.js` and `/metrics` (serving `INDEX`), the two tests above.
- `index.html`: header nav, the hidden `<h1>` move for logs, the metrics view section.
- `app.css`: nav, chart box, legend, readout, table scroll box, the uPlot layout rules, new tokens.
- `app.js`: view choice by path, nav href refresh. `metrics.js` (loaded by `app.js` on `/metrics`): names loading, the metrics form and query, chart, legend, table. Reuse `fieldError`, `readFilters` range logic, `parseAttrs`, `post` (made to take a URL), `failure`, `showSignin`, `setStatus`. `showView` learns a third view and the title "Metrics".
- `README.md`: the new tokens and the nav component.

## UI acceptance criteria

Navigation:

1. The header on both pages shows Logs and Metrics links. The current one has `aria-current="page"`, bold text and an accent bottom border.
2. With "Last 6 hours" on logs, following Metrics opens `/metrics?range=6h` with Last 6 hours selected. A custom range carries `from` and `to` the same way, in both directions.
3. Back after following a nav link returns to the previous page with its URL.

Metrics view:

4. `/metrics` with no `name` shows the "Pick a metric" notice and sends a `/api/metrics/names` request, not a query.
5. Picking a histogram metric offers only p95, p50, p99, Other quantile with p95 selected; a counter offers Rate per second and Last value with Rate selected.
6. With Auto step, the request's `step_nanos` matches the ladder: 1 minute for 1 hour, 10 minutes for 24 hours, 6 hours for 31 days. The start is a multiple of the step.
7. A result with `null` steps shows breaks in the line, never a line drawn to 0. A value with `null` on both sides shows as a dot.
8. A result with 23 groups draws 8 lines, lists 15 in "15 more lines", and the status says "Showing 8 of 23 lines". Checking a 9th shows "Up to 8 lines at once. Uncheck one first." and draws nothing new.
9. Hovering or tapping the chart updates "At hh:mm" and each legend value. Leaving shows "Latest values".
10. The data table lists one row per step, one column per drawn line, "no value" for `null`, and matches the chart.
11. Reloading a charted URL restores every field and the same chart.
12. Each client check and each mapped `400` shows its field error, and the unmapped ones the panel, with the copy above. A `503` is retried once.
13. An empty `groups` answer shows the "No data" notice with the real range.

Layout and accessibility:

14. At 320 px wide and at 200% zoom on a 1280 px window, the page has no horizontal scrollbar, with a 100-character group name in the legend. The table scrolls inside its box.
15. Switching the OS theme redraws the chart with the dark tokens; every series colour meets the contrast table.
16. The whole flow works with the keyboard alone in the focus order above, including toggling legend lines and reading the table.
17. A screen reader reads the chart's summary, then can reach every value through the legend and the table. Hovering does not trigger announcements.
18. The network panel shows requests to the page's own origin only. `uplot.js` is 51 KB or so, and the project's own assets stay under the new budget.

## Dependencies

- Existing: README tokens and components, the logs page form helpers, the session cookie (ADR 0004), `POST /api/metrics/query`.
- Must land first or with this story: the `/names` kind and unit extension, the `/metrics` and `/uplot.js` asset routes, the new tokens in `README.md`.
- New third-party file: uPlot 1.6.32 (MIT), vendored, no build step.

## Open decisions

1. `/names` shape: replace `names` with `metrics` (proposed, the API is one release old and the page is its only consumer) or keep `names` and add `metrics` next to it.
2. uPlot (51 KB, proposed) or a hand-written SVG chart (about 6 to 10 KB, more code to own). The issue already leans to uPlot.
3. Only the time range is shared. Should each page also remember its own last filters when you come back (for example in `sessionStorage`)? Proposed: no, until someone asks.
4. `uplot.js` is injected by `metrics.js` on `/metrics` only, after the first successful query that returns data. The logs page never loads it, which saves 52 KB per logs load.

## Tags of the picked metric (story #205)

Job: when I pick a metric, I want to see its tags, their values and how many Series it has, so I know what to filter on and which tag makes the metric big.

### Flow

1. Each "Show chart" (or a load with `name` in the URL) also sends the tags request, in parallel with the chart query, for the same metric name and time range. Group by and attribute filters do not apply: the counts are for the whole metric. A new submit aborts the previous tags request, as for the chart.
2. The tags section fills in on its own. The chart and the tags never wait for each other, and a failure of one leaves the other alone.
3. Exits: success (Series count and tag list), no tags, no Series in the range, or the tags error panel. `401` goes to sign-in as everywhere.

The UI needs from the endpoint: the Series count, and per tag the key, whether it is a resource or a point attribute, the distinct value count, and up to 20 values each with its Series count, most Series first. A key present as both a resource and a point attribute is two tags, one per kind, because queries filter them differently.

### Layout

A `<section class="tags" aria-labelledby="tags-heading">` after `#chart-region`, inside `<main>`, hidden until the first "Show chart". It sits on `--color-bg`, `margin-top: var(--space-5)`.

```
wide (1280 px, main column 72rem)
| Tags                                                                  | h2
| 1,204 Series of system.cpu.usage in this time range, 4 tags.          | summary line
| > host  resource attribute, 12 values                                 | details, closed
| v cpu  point attribute, 8 values                                      | details, open
|     Value     Series                                                  |
|     cpu0         151                                                  |
|     cpu1         151                                                  |
| > state  point attribute, 3 values                                    |
| v k8s.pod.name  resource attribute, 57 values                         |
|     Value                                 Series                      |
|     api-7c9f8d6b5-x2x9z                       41                      |
|     ... 20 rows ...                                                   |
|     and 37 more                                                       |

narrow (320 px)
| Tags                         |
| 1,204 Series of              |
| system.cpu.usage in this     |
| time range, 4 tags.          |
| > host                       |
|   resource attribute,        |
|   12 values                  |
| v k8s.pod.name               |
|   resource attribute,        |
|   57 values                  |
|   Value              Series  |
|   api-7c9f8d6b5-             |
|   x2x9z                  41  |
|   and 37 more                |
```

- Heading: `<h2 id="tags-heading">Tags</h2>`, `--text-base`, `--weight-bold`, as the notice heading.
- Summary line: `<p id="tags-summary" role="status">`, `--color-text-muted`. It is the only line that changes for loading, empty, no tags and success.
- Tag list: a `<ul>` with no bullets, one `<li>` per tag holding a `<details class="more-filters">`, closed by default. It reuses that summary style: `min-height: var(--target)` and the triangle marker. Tags are sorted by distinct value count, highest first, then by key, so the tag that makes the metric big is on top.
- Tag summary content: the key in `--font-mono`, a space, then `<span class="hint">` with "resource attribute, 12 values" or "point attribute, 1 value". The kind is a word, never a colour. In the narrow layout the hint wraps under the key (`flex-wrap: wrap` on the summary, hint indented by the marker width as `.gval` does). Keys wrap with `overflow-wrap: anywhere`.
- Values: a `<table class="tag-values">` inside the details, reusing the `.table-box` cell rules (`--space-1` `--space-3` padding, `--color-border` bottom line, `--text-small`, `--font-mono` cells). Columns "Value" (left aligned, `white-space: normal; overflow-wrap: anywhere`) and "Series" (right aligned, numbers grouped as "1,204"). The table is `width: auto` with no scroll box: the value column wraps, so it never needs one. `<caption class="visually-hidden">` reads "Values of k8s.pod.name".
- Value text: a string as is, an empty string as `(empty)` in `--color-text-muted`, an Int as its digits (`9007199254740993`), a Double that is a whole number with `.0` (`1.0`), any other JSON value as its JSON text.
- More than 20 values: the 20 rows, then `<p class="hint">and 37 more</p>` under the table, where 37 is the distinct count minus 20. With 20 values or fewer there is no such line.

### States

| State | Tags section | Summary line |
|---|---|---|
| No metric picked yet | hidden | |
| Loading, first time | heading and summary line only | "Loading tags…" |
| Loading, after a previous result | previous list stays at `opacity: 0.6`, section `aria-busy="true"`. Open tags close when the new result arrives. | "Loading tags…" |
| Success | list as above | "1,204 Series of system.cpu.usage in this time range, 4 tags." (singular: "1 Series", "1 tag") |
| No tags | no list | "1 Series of my.metric in this time range. This metric has no tags." |
| No Series in the range | no list | "No Series of my.metric in this time range." |
| Error (`400`, `500`, network, `503` after the `post` retry) | error panel in the section, list removed | empty |
| `401` | sign-in view | |

The error panel is a second `.error-panel` with `role="alert"`, as logs has `more-error-panel`. It holds the heading "Can't load the tags", the same sentences as the chart for `503`, `500` and network, and a "Try again" secondary button that re-sends only the tags request. Focus does not move to it: the chart stays the main result, and the alert role announces it.

Focus and disabled: summaries and the button use the README focus outline. Nothing is disabled.

### Tokens

No new tokens. Used: `--color-bg`, `--color-text`, `--color-text-muted` (summary line, kind and count, "and N more", `(empty)`), `--color-border` (table lines), `--color-danger` (panel), `--color-accent` (focus), `--font-mono` (keys, values, counts), `--text-base`, `--text-small`, `--weight-bold`, `--space-1` to `--space-5`, `--target`, `--focus-width`, `--radius`. Every pair is in the README contrast table for light and dark (muted on bg 6.9 and 8.2, border on bg 3.9 and 4.8). Nothing draws on canvas, so the theme switch needs no script.

### Accessibility

- Focus order after the chart: each tag summary in list order, then "Try again" when the panel shows. Tables are not focusable (no scroll box).
- Each summary reads "host resource attribute, 12 values". Enter and Space toggle it (native `<details>`).
- Values table: `<th scope="col">` "Value" and "Series", caption as above.
- `#tags-summary` is a polite live region, so a screen reader hears "Loading tags…" then the count. This is a second status region on the page, allowed here because the chart and the tags finish at different times.
- At 320 px and at 200% zoom on a 1280 px window, nothing scrolls sideways with a 200-character value or key.

### Copy

| Element | Text |
|---|---|
| Heading | Tags |
| Loading | Loading tags… |
| Success | {n} Series of {name} in this time range, {k} tags. |
| No tags | {n} Series of {name} in this time range. This metric has no tags. |
| No Series | No Series of {name} in this time range. |
| Kind | resource attribute / point attribute |
| Count | {n} values / 1 value |
| Columns | Value, Series |
| Caption | Values of {key} |
| Overflow | and {n} more |
| Empty value | (empty) |
| Error heading | Can't load the tags |
| Retry | Try again |

### Size

Always-loaded assets are at 47,223 of 61,440 B, `metrics.js` at 15,188 of 20,480 B, and `charts.js` at 8,846 of 12,288 B. Aim for under 2 KB added in total: the section and its panel in `index.html`, about 5 CSS rules (reuse `.more-filters`, the `.table-box` cell rules, `.hint`, `.error-panel`), and one render function. `charts.js` only loads after a chart with data, so tags code placed there would need that load moved. The architect picks.

### Affected surfaces (hints)

`index.html` (tags section after `#chart-region`), `app.css` (`.tags`, `.tag-values`), `metrics.js` `runQuery` (start the parallel request) and a render function, the new endpoint in `telemetry-api` and `docs/install.md`.

### UI acceptance criteria

1. Show chart for `system.cpu.usage` shows "Tags" and "{n} Series of system.cpu.usage in this time range, {k} tags.", with `n` equal to the distinct Series in the range.
2. Each tag shows its key, "resource attribute" or "point attribute", and "{n} values". Tags are ordered by value count, highest first.
3. Opening `host` lists its values with Series counts, most Series first. This is the success signal of the story.
4. A tag with 57 values lists 20 rows, then "and 37 more". A tag with 20 values shows no such line.
5. A metric without tags says "This metric has no tags." and shows no list.
6. Attribute filters and Group by change the chart but not the tag counts.
7. A failing tags request shows "Can't load the tags" with "Try again" while the chart still draws. A failing chart still shows the tags.
8. At 320 px and at 200% zoom: no horizontal scroll with a 200-character value, and summaries wrap under the key.
9. Light and dark themes both meet the README contrast table. Kinds are told apart by text only.
10. With the keyboard alone, every tag opens. A screen reader hears the summary line when it changes.
11. The asset budget test still passes.

### Open questions (not blocking)

1. "Tag" is not in `CONTEXT.md`. Proposed: add it as "a resource or data-point attribute key of a metric, with its values".
2. A metric with many tag keys (say 100) makes a long list. Proposed: no cap on keys until someone hits it. The API caps values per tag only.

## Filter by a tag value (story #206)

Job: when I see which values a tag has, I want to click one to chart only its Series, so I go from "which hosts exist" to "how is this host doing" in one step.

This is deliberately small. A value click writes one line into the existing Attributes field and runs the existing chart query. There is no new filter UI, no chip, no new token. The Attributes field, the "More filters (N active)" summary and the `attr` URL parameter are the only places a filter lives.

### Flow

1. The operator opens a tag (for example `host`) and clicks a value (`web-1`).
2. In the Attributes field, every line whose key is `host` is removed, then `host="web-1"` is added at the end. Lines for other keys stay, so they still apply (all lines must match, as today). Several values of one key are out of scope, so a click replaces rather than adds.
3. "More filters" opens and its summary updates ("More filters (1 active)"), as when a page loads with `attr` in the URL.
4. The chart re-runs as if "Show chart" was pressed, with every current field value. On success the existing `history.replaceState` writes the URL, so it holds `attr=host="web-1"` and a reload restores the filtered chart.
5. The tags request does not re-run: the tag counts ignore attribute filters (#205), and re-rendering the list would close the open tag and drop focus. Only the pressed state of the value buttons updates.
6. Clicking the pressed value again removes the `host` line(s), opens nothing new, and re-runs the chart: every Series shows again. Removing the line by hand and pressing "Show chart" does the same.

Exits: success (filtered chart), no data (the existing "No data" notice, which already says "remove a filter"), field error or chart error (existing copy and panel; the field keeps the line so "Try again" or a second click works).

### The clickable value

- Each value cell in `.tag-values` holds a `<button type="button" class="tag-value" aria-pressed="false">` whose visible text is the value text from #205 (`(empty)` stays `(empty)` in muted text).
- Accessible name: `aria-label="Show only {key}={value text}"`, for example "Show only host=web-1". It contains the visible text, so voice control works. With `aria-pressed` a screen reader reads "Show only host=web-1, toggle button, not pressed".
- Pressed: `aria-pressed="true"` when the Attributes field parses (`parseAttrs`) to a value for this key that is strictly equal to this value. The state is set when the tags render and after each value click. Hand edits to the field show on the next render or click.
- Line written: a string is always quoted (`host="web-1"`, `code="500"`, `host=""`), so `typed` never turns it into a number or boolean. Booleans and numbers are written as their text: an Int as digits and a whole Double with `.0` (`cpu=0`, `ratio=1.0`, `ok=true`).
- Not clickable (rendered as plain text, as today): a value with a line break, an array, map or bytes value, a number whose written line does not read back as the same Int or Double (for a browser without JSON source text, an integer beyond 2^53), and every value of a key that contains `=`, a line break, or leading or trailing spaces. These cannot be written as one Attributes line that matches back.
- Style: the button resets to the cell's look and carries the cell padding so the whole cell is the target: `font: inherit; color: var(--color-accent); text-decoration: underline; background: none; border: 0; padding: var(--space-1) var(--space-3); width: 100%; text-align: left; cursor: pointer`, with the cell padding set to 0. Pressed adds `font-weight: var(--weight-bold)` and drops the underline, so the state does not depend on colour. Focus is the global `:focus-visible` outline. Row height is about 28 px, above the 24 px floor.

### Resource and point attributes

The chart filter matches a line if the Series has that key and value as a point attribute or as a resource attribute (`MetricQuery::matches`). So a click on `host=web-1` under "resource attribute" also keeps Series whose point attribute `host` is `web-1`. When a key shows as two tags (one per kind), the same value in both writes the same line, and both buttons show pressed. The UI does not try to filter one kind only; that would need a new filter in the API. Number types follow the filter: an Int `1` is written `1` and a Double `1.0` is written `1.0`, so each matches only its own type.

### States

| State | Value buttons | Rest of the page |
|---|---|---|
| No filter on this key | `aria-pressed="false"`, underlined accent text | as today |
| Chart loading after a click | stay enabled; a second click aborts the first query (existing abort) | "Loading chart…", chart `aria-busy` |
| Filter active, chart drawn | clicked value pressed (bold, no underline), others not | status line with the line count; "More filters (N active)"; URL has the `attr` |
| Filter active, no data | value stays pressed | existing "No data" notice |
| Chart error | value stays pressed | existing panel, focus moves to its heading (existing behaviour) |
| Tags loading again (Show chart) | previous list at `opacity: 0.6`, still clickable | as #205 |
| Value not clickable | plain text, no button | |

Disabled: nothing is disabled.

### Accessibility

- Focus order inside an open tag: each value button in row order. Focus stays on the clicked button; the status line (`role="status"`) announces "Loading chart…" and then the result.
- Enter and Space activate the button (native `<button>`).
- Contrast: `--color-accent` on `--color-bg` is 6.4:1 light and 8.7:1 dark, the same link colour the dashboards page uses. Pressed is told by weight and the missing underline, plus `aria-pressed`.
- At 320 px and 200% zoom a 200-character value still wraps inside the button (`overflow-wrap: anywhere` on the cell is inherited).

### Copy

| Element | Text |
|---|---|
| Button name | Show only {key}={value text} |

No other new copy. Everything else reuses the field, summary, notice and panel text above.

### Size

About 15 lines of `metrics.js` (button in `tagItem`, a click handler that edits the field and calls the chart query without `runTags`, a pressed sync) and one or two CSS rules. Under 1 KB added.

### Affected surfaces (hints)

`metrics.js` `tagItem` (button and its line), `runQuery` (a way to skip `runTags`), `updateSummary` reuse; `app.css` (`.tag-value`, cell padding). No change to `index.html`, the API or the URL format.

### UI acceptance criteria

1. Clicking `web-1` under `host` adds `host="web-1"` to Attributes, opens "More filters", shows "More filters (1 active)", and the chart shows only Series with that value.
2. After the chart loads, the URL has `attr=host="web-1"` (encoded); a reload shows the same filtered chart and the button pressed.
3. With `host="web-1"` active, clicking `web-2` replaces the line (one `host` line), and a `service.name` line stays.
4. Clicking the pressed value removes the `host` line and the chart shows every Series again; the URL has no `attr` for `host`.
5. The tags section does not reload on a value click; the open tag stays open and focus stays on the button.
6. A string that looks like a number (`"500"`) and `(empty)` both filter correctly.
7. Pressed is visible without colour (bold, no underline) and announced as pressed.
8. Keyboard alone: Tab to a value, Enter filters, Enter again removes.
9. The asset budget test still passes.

### Open questions (not blocking)

1. On a narrow screen the chart is above the tags, out of view after a click. Proposed: no scroll and no focus move; the status line announces the result. Revisit if operators miss it.
2. `replaceState` keeps one history entry per page, as today. Back does not undo a click. Proposed: keep it.

## Series count in the metric list (story #207)

Job: when I open the Metrics page, I want to see how many Series each metric has over the selected time range and sort by that, so I can name the metric that grows too big without charting each one.

### Why a table and not the datalist

The metric list today is the `<datalist id="metric-names">` behind the Metric field. A datalist cannot carry a second column, browsers render an option `label` differently (some show it instead of the name), its order is up to the browser, and it shows only while the field has focus. So the count and the sort live in a new disclosure with a plain table. The datalist stays as it is: names only, in name order, filtered by typing as the browser does today.

### API

`POST /api/metrics/names` adds one integer per entry, assumed `series`: the distinct Series of that (name, kind, unit) in the range. The UI adds up the entries of one name, so a name stored with two kinds or units is still one row, as the datalist already dedupes names. The 1000 cap and `truncated` are unchanged. The cap applies in name order before any count, so with `truncated` the biggest metric can be missing, and the UI says so.

### Flow

1. The names load for the range, as today. The new "Metrics in this time range" disclosure fills from the same response. No new request.
2. The operator opens it. Rows are in name order, as today.
3. They set "Sort by" to "Series, most first". The rows reorder at once, biggest first. The top row is the answer (success signal).
4. Optional exit: each metric name is a link to `/metrics?<range params>&name=<name>`, so following it charts that metric, as a URL with `name` does today.

### Layout

A `<details class="more-filters metric-list" id="metric-list">` right after `#metrics-form`, before `#metrics-status`, closed by default. It reuses the More filters summary style (triangle marker, `min-height: var(--target)`), with `margin-top: var(--space-4)`.

```
wide (48rem and up)
| > 342 metrics in this time range                                     | summary, closed
| v 342 metrics in this time range                                     | summary, open
|   Sort by                                                            |
|   [Name             v]                                               | 12rem
|   Metric                                              Series         |
|   http.server.request.duration                         1,204         |
|   process.cpu.time                                         8         |
|   system.cpu.usage                                       151         |

narrow (below 48rem)
| v 342 metrics in this time   |
|   range                      |
|   Sort by                    |
|   [Series, most first     v] |
|   Metric             Series  |
|   http.server.request.       |
|   duration            1,204  |
|   system.cpu.usage      151  |
```

- Inside the details: a `.field` with `<label for="metric-sort">Sort by</label>` and `<select id="metric-sort">`, then the truncation hint when needed, then `<table class="tag-values metric-counts">`.
- The select is `width: 12rem` in the wide layout and full width in the narrow one, like the other selects.
- Table: `width: 100%`, reusing the `.tag-values` cell rules (padding `--space-1` `--space-3`, `--color-border` bottom line, `--text-small`, `--font-mono` cells). Columns "Metric" (left aligned, `white-space: normal; overflow-wrap: anywhere`) and "Series" (right aligned, `white-space: nowrap`). No scroll box: the name column wraps. `<caption class="visually-hidden">Metrics in this time range and their Series</caption>`.
- Metric cells hold an `<a>` with `display: flex; align-items: center; min-height: var(--target)`, so each row is a 44 px target. Links use `--color-accent` as every link does.
- The page scrolls for a long list. No inner scroll box and no cap below the API's 1000.

### Sort

- `<select id="metric-sort">` with "Name" (value `name`, default, A to Z) and "Series, most first" (value `series`). A select, not clickable column headers, because it is native, needs no extra key handling and states the order in words.
- Series order: count descending, then name ascending for ties.
- On change, only the `<tbody>` is rebuilt. Focus stays on the select. The `<th>` of the active column carries `aria-sort="ascending"` (Metric) or `aria-sort="descending"` (Series). The other `<th>` has none.
- The choice is kept while the page lives: a range change reloads the names and keeps the chosen sort. It is not written to the URL and resets to Name on reload. The URL holds the chart, and the list is a way to find a metric, not part of the chart (open question 1).

### Filter by typing

Typing in the Metric field filters only the datalist, as today. It does not filter the table: after a chart the field holds one full name, and a table cut to one row would hide the list the operator came for. Finding one name among 1000 is the datalist's job, or the browser's find in page.

### Numbers

Counts are grouped with `toLocaleString("en-US")` ("1,204"), as the Tags section does. The summary count is the number of rows (distinct names), grouped the same way.

### States

| State | What the user sees |
|---|---|
| Loading (first load or range change) | The details stays where it is, summary "Loading metrics…", table removed. Its open or closed state is kept. |
| Success | Summary "{n} metrics in this time range" (singular "1 metric in this time range"), select, table. |
| Truncated | Summary "First 1,000 metrics in this time range". Above the table, `<p class="hint">`: "Only the first 1,000 names in name order are listed, so the biggest metric may be missing. Pick a shorter time range to see them all." The existing Metric field hint stays. |
| No metrics in the range | The details is hidden. The existing "Pick a metric" notice already says no metrics were stored. |
| Names failed | The details is hidden. The existing Metric field hint already says suggestions are not available. |
| `401` | Sign-in view, as today. |
| Focus | Summary, select and links use the README focus outline. |
| Disabled | Nothing is disabled. |

### Tokens

No new tokens. Used: `--color-text`, `--color-text-muted` (summary marker, hint), `--color-accent` (links, focus), `--color-border` (row lines), `--font-mono`, `--text-small`, `--space-1`, `--space-3`, `--space-4`, `--target`, `--focus-width`. All pairs are in the README contrast table.

### Accessibility

- Focus order: after Show chart, the metrics summary, then (when open) Sort by, then each metric link in table order, then the chart region as before.
- Summary and select are native: Enter and Space toggle the details, arrow keys change the select.
- No live region for the sort: the screen reader reads the select's new value, and `aria-sort` gives the order during table navigation.
- Each link's name is the metric name. The Series count is in the same row and read with it in table navigation.
- At 320 px and at 200% zoom on a 1280 px window, nothing scrolls sideways with a 200-character metric name.

### Copy

| Element | Text |
|---|---|
| Summary | {n} metrics in this time range / 1 metric in this time range / First 1,000 metrics in this time range |
| Loading | Loading metrics… |
| Sort label | Sort by |
| Sort options | Name / Series, most first |
| Columns | Metric, Series |
| Caption | Metrics in this time range and their Series |
| Truncated hint | Only the first 1,000 names in name order are listed, so the biggest metric may be missing. Pick a shorter time range to see them all. |

### Affected surfaces (hints)

`telemetry-sqlite` `metric_names` and the names port (count distinct Series per entry), `telemetry-api` `encode_names`, `docs/install.md` (response shape), `index.html` (the details after `#metrics-form`), `app.css` (`.metric-list`, a link rule for `.metric-counts`, the `.tag-values` selectors extended if needed), `app.js` `loadNames` (fill the table from `state.metrics`) and one sort-and-render function that reuses `rangeParams` for the link hrefs. Aim for under 1.5 KB added to the always-loaded assets.

### UI acceptance criteria

1. With metrics stored, the closed summary reads "{n} metrics in this time range", where n is the number of distinct names.
2. Opened, each row shows a metric name and its Series count over the range, grouped ("1,204").
3. Default order is by name, A to Z. Choosing "Series, most first" puts the metric with the most Series in the first row, ties by name. This is the success signal.
4. The active column header has the matching `aria-sort`, and focus stays on the select after the change.
5. Changing the time range reloads the counts, keeps the sort choice, and shows "Loading metrics…" meanwhile.
6. Following a metric link opens `/metrics` with the same range and that `name`, and the chart draws.
7. A `truncated` answer shows "First 1,000 metrics in this time range" and the truncated hint.
8. With no metrics, or a failed names request, the details is hidden and the existing notice or hint shows.
9. Typing in the Metric field filters the datalist and leaves the table whole.
10. At 320 px and at 200% zoom: no horizontal scroll with a 200-character name, and every link row is at least 44 px high.
11. With the keyboard alone: open the summary, change the sort, reach and follow a link. Light and dark themes meet the contrast table. The asset budget test still passes.

### Open questions (not blocking)

1. Sort is not in the URL. Proposed: add `sort=series` only if an operator asks to bookmark it.
2. The cap applies before the count, so a range with more than 1000 names can hide the biggest metric. Resolved: no server-side order by Series on `/names`, the hint tells the operator to narrow the range.

## Out of scope

Several metrics on one chart, drag to zoom, stacked or bar charts, live refresh, attribute key suggestions, a link from a chart point to the logs of that minute, dashboards, and for tags several values of one key at once and a server-side sort of the metric list by Series. Add them when an operator asks.
