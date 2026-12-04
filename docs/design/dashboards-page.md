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
- Room for later kinds: a full-width Panel (logs) uses `grid-column: 1 / -1`; a run of value tiles goes in one full-width child with its own flex row (see "Value tiles"). The logs Panel is not built yet.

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
- `<h2>` Panel title, `--text-base`, `--weight-bold`, `overflow-wrap: anywhere`. Without a title in the config, the heading is "{metric}, {aggregation label}", for example "http.server.request.duration, p95", or "go_gc_duration_seconds, quantile 0.75" for `{quantile = 0.75}`.
- Under it, the metrics chart region as is: unit hint, chart (`--chart-height`), readout, legend with checkboxes, "N more lines" details, "Show data as a table" details. Same uPlot options, series colours, dashes, 8-line cap, gaps and dots, formatting and theme redraw. A `ResizeObserver` per chart box.
- Notices and error panels inside a card use `<h3>`; the `.notice h2, .error-panel h2` rule must cover `h3` too.

## Panel states

| State | Inside the card | Focus |
|---|---|---|
| Waiting (queued behind other Panels) and loading | Text "Loading chart…" in `.status` style, not a live region, only before the card's first result. On a range change, a Variable change or Try again, the previous body (chart, tiles, log list, notice or error panel) stays at `opacity: 0.6` with no loading line; the card has `aria-busy="true"`. Try again does nothing while that Panel is already loading. Height rules in "Steady layout" below. | unchanged |
| Success | Chart region as on metrics | unchanged |
| Partial: more than 8 lines, gaps | As on metrics | unchanged |
| No data | Notice "No data" / "Nothing recorded for {metric} between {range}. Try a wider time range." | unchanged |
| Error (`400`, `500`, network, `503` after one retry) | Error panel with heading "Can't load this chart", the metrics error sentence for that response, and "Try again", which reruns this Panel only. No `role="alert"`: several failing cards would each interrupt. The page status line reports failures instead. | unchanged |
| `401` | Whole page goes to the sign-in view | token input |

A `400` that the metrics page maps to a field (wrong aggregation for the metric kind) shows in the panel as "The server refused the query: {error}. Fix this Panel in the config file." There is no field to point at.

## Value tiles

Story #183, "Show one number on a Dashboard". A `value` Panel shows one number per Group for the whole time range, with the metric's unit. Everything not said here works as for a `timeseries` Panel: the card, the queue of 2 queries, the units call, the status line, abort on a new range, `401`.

### Job

When I glance at a Dashboard, I want to read the state of my service as a number, so I can tell how it is doing without reading a chart.

### Config and API shape

- A new Panel kind with the same fields as `timeseries`: `{"kind": "value", "title": "Errors", "query": {"metric": "...", "aggregation": "rate", "by": [], "attributes": {}}}`. `title` is optional with the same fallback heading, "{metric}, {aggregation label}". It reads metrics only. #185 adds its thresholds next to `query` in this object.
- The definitions endpoint returns it in config order, as is. No new endpoint.
- The query is one `POST /api/metrics/query` with exactly one Step covering the range: `start_unix_nano` is the range start (no `alignStart()`), `end_unix_nano` the range end, `step_nanos` their difference. `autoStep()` is not used. The 31-day range cap keeps this valid.
- The answer has one value per Group. The API already leaves out Groups with no value, so zero Groups means no data.

### Anatomy

The Panel is the unit of loading, error and retry, because it is one query. The tile is the unit of a value, because #185 colours one value. So one Panel card holds one tile per Group.

```
+-- section.panel.value-panel ------------+
| Errors                               h2 |
| +-- li.tile -------+ +-- li.tile -----+ |
| | route=/orders    | | route=/cart    | |   group label, only with `by`
| | 1234 requests    | | 42 requests    | |   number, then unit
| +------------------+ +----------------+ |
+-----------------------------------------+
```

- Card: the existing `section.panel` (border, `--radius`, `--space-3` padding, `--color-bg`), `<h2>` title, the same loading text, notice and error panel.
- Tiles: a `<ul class="tiles">` in place of the chart box, `display: flex; flex-wrap: wrap; gap: var(--space-2)`. One `<li class="tile">` per Group, in the order the API returns them (a Panel with thresholds puts the worst first, see "Worst tiles first"): `flex: 1 1 8rem; min-width: 0`, padding `--space-2` `--space-3`, `--radius`, `--color-surface` background, a flex column with gap `--space-1`.
- Group label, only when `by` is set: the chart legend's group name (`key=value, key=value`, `(none)` for a null) in a `<span class="tile-label">`, `--font-mono`, `--text-small`, `--color-text-muted`, `overflow-wrap: anywhere`. Without `by` there is one tile and no label: the `<h2>` names it.
- Value: one `<p class="tile-value">` holding the number in `--text-value`, `--weight-bold`, `--color-text`, then a space, then the unit in a `<span>` at `--text-base`, `--color-text-muted`. It is one text run, so it reads as "1234 requests". It may wrap between number and unit; the unit uses `overflow-wrap: anywhere`.
- All Groups show. The API caps a Query at 100 Groups, and the Panel author chose the `by`.

### Number and unit

- Unit: as in "Units" of `metrics-page.md`: the `/names` unit, `{requests}` shown as `requests`, `1` and empty shown as nothing, `/s` added for `rate` (`per second` when there is no unit, and always for a summary, whose rate counts observations). No unit found (names call failed or timed out, or the metric has several units): the number shows alone.
- Number: the chart format, 3 significant digits, `k`, `M`, `G` from 10,000. One change for tiles: from 1,000 to 9,999 the value is rounded to a whole number, so 1234 shows `1234`, not `1230`.
- `0` is a real value and shows as `0`. No data never shows as `0` (see states).

### Layout

- A run of consecutive `value` Panels, in config order, goes into one `<div class="tile-row">` grid child with `grid-column: 1 / -1`, `display: flex; flex-wrap: wrap; gap: var(--space-3)`, and `--space-4` from `48rem` up to match the grid gap. A `timeseries` Panel between two runs splits them into two rows.
- Each value card is a flex item, `flex: 1 1 14rem; min-width: 0`.
- Cards on the same flex line have the same height: `.tile-row` keeps the default `align-items: stretch` (no `flex-start`), and the card's own `align-content: start` keeps its title and tiles at the top. See "Panel alignment".
- Wide (48rem and up): cards sit side by side, several per row, and wrap. A lone card stretches to the row width, its number on the left.
- Narrow (below 48rem): at 320 px each card takes the full width; from about 30rem two fit. Tiles inside a card wrap the same way. 200% zoom gives the narrow layout.

```
wide:
| +-- Errors -------+ +-- p95 latency ------------------+ +-- Up ---+ |
| | [ 42 requests ] | | [route=/orders] [route=/cart]   | | [ 1 ]   | |
| |                 | | [ 1.18 s      ] [ 0.4 s       ] | |         | |
| +-----------------+ +---------------------------------+ +---------+ |
| +-- Request rate (timeseries) ---+ +-- Latency (timeseries) ---+    |
```

### States

| State | Inside the card |
|---|---|
| Loading, queued | "Loading value…" in `.status` style. On a range change the previous tiles stay at `opacity: 0.6`, and the card has `aria-busy="true"`. |
| Success | The tiles |
| No data (zero Groups) | The Panel notice: "No data" / "Nothing recorded for {metric} between {range}. Try a wider time range." No tile, no `0`. |
| Error | The Panel error panel with the heading "Can't load this value", the same sentences as a chart (including the `400` sentence "Fix this Panel in the config file."), and "Try again" for this Panel only. |
| A Group value is `null` (not expected from the API) | That tile shows "No data" at `--text-base`, `--color-text-muted`, in place of the number. |

Focus and disabled: a value card has no control except Try again. Nothing is disabled.

### Accessibility

- The card keeps `aria-labelledby` on its `<h2>`. Grouped tiles read as a list ("list, 3 items"), each item as its label then its value: "route=/orders", "1234 requests".
- Tiles are not live regions. The page status line stays the only announcement, written once per load.
- Contrast: value `--color-text` on `--color-surface` 15.2 / 13.3; unit and label `--color-text-muted` on `--color-surface` 6.2 / 7.2.
- Focus order: unchanged, with the Try again of each failed value card in config order.
- No horizontal scroll at 320 px or 200% zoom with a 100-character title, group name or unit, and a value like `-123 G requests/s`.

### Room for #185 thresholds

- The state belongs to one tile. #185 sets a class on `li.tile` (for example `tile-warn`) and adds a text level label inside the tile, after the group label and before the value, so colour is never the only cue. This story renders neither and reserves no space.
- Colours come from tokens. There is no green token today, so #185 picks or adds one in `README.md`.
- A Panel with no data has no tile, so it never has a threshold state.

### Tokens

One new token, added to `README.md`: `--text-value` `2rem`, the tile number. `--text-title` (1.25rem) is too close to the bold 1rem `<h2>` to lead the card. Also used: `--color-bg`, `--color-surface`, `--color-border`, `--color-text`, `--color-text-muted`, `--font-mono`, `--text-base`, `--text-small`, `--weight-bold`, `--space-1` to `--space-4`, `--radius`.

### Copy

| Element | Text |
|---|---|
| Loading | Loading value… |
| Error heading | Can't load this value |
| No data | No data / Nothing recorded for {metric} between {range}. Try a wider time range. |
| `null` value in a tile | No data |

### Affected surfaces

Hints for the architect: the `Panel` enum and `validate_dashboards` in `telemetry` (a `Value` kind with the same query checks), the dashboard examples in `deploy/config.example.toml` and `docs/install.md`, `dashboards.js` (a `value` entry in `KINDS`, the tile row when cards are placed, the per-kind loading and error text), `dashboards.css` (tile row, card, tiles), `README.md` (token, done). `fmt` and `unitLabel` live inside `charts.js`. A value Panel needs no uPlot, so the architect decides whether to load `charts.js` alone or move the two helpers. Budget: `dashboards.js` with `dashboards.css` is at 14,220 B of 24 KiB.

### UI acceptance criteria

1. A `value` Panel without `by` shows one tile with one number for the whole range and the metric's unit (`/s` added for `rate`). Its request has `step_nanos` equal to `end_unix_nano - start_unix_nano`.
2. A `value` Panel with `by` shows one tile per Group, each with its group label.
3. Consecutive `value` Panels sit side by side in one full-width row at 48rem and up, wrap when they do not fit, and stack at 320 px. A `timeseries` Panel between them splits the row.
4. No Group in range shows "No data" and the explanation, never `0`. A real `0` shows `0`.
5. 1234 shows `1234`, 12345 shows `12.3 k`, 0.001234 shows `0.00123`.
6. A failing value Panel shows "Can't load this value" with Try again, which reruns only that Panel.
7. No horizontal scroll at 320 px or 200% zoom. The asset tests pass (budget, no `innerHTML`, no inline style, no em dash).

### Open questions

1. Not blocking, but it touches the success signal. "timonier's error count over the range" has no direct aggregation. For a counter, `rate` gives the average per second over the range and `last` gives the running total since the counter started. Neither is "errors in the last 6 hours". Accept `rate` for now, or add an `increase` aggregation in its own story?
2. Not blocking. All Groups show, up to the API's 100. Cap the tiles (for example at 8, like chart lines) only if a real Dashboard needs it.

## Thresholds on value tiles

Story #185, "Colour a Dashboard number by thresholds". A `value` Panel may set thresholds next to its `query`. Each tile then shows a level, OK, Warning or Critical, as a text label and a coloured bar. Everything not said here works as in "Value tiles". Thresholds on `timeseries` Panels are out of scope.

### Job

When I glance at a Dashboard, I want each number to tell me if it is fine or not, so I can spot a problem without knowing the healthy range of every metric by heart.

### Config shape

Two named limits and a direction, next to `query` in the Panel:

```toml
[[dashboards.panels]]
kind = "value"
title = "Latency p95"

[dashboards.panels.query]
metric = "http.server.request.duration"
aggregation = "p95"

[dashboards.panels.thresholds]
warn = 0.5
critical = 1
# worse = "lower"   for a number where less is bad, like free disk
```

The definitions endpoint returns it as is: `"thresholds": {"warn": 0.5, "critical": 1, "worse": "higher"}`, with `worse` filled in when the config leaves it out.

- `warn` and `critical` are numbers in the unit of the raw query result, before any `k`, `M` or `G` prefix: seconds for the example above, per second for `rate`. Both are optional, but at least one must be set.
- `worse` is `"higher"` (the default) or `"lower"`.
- `validate_dashboards` rejects these at startup, with a message that names the Dashboard and the Panel:
  - `thresholds` on a `timeseries` Panel.
  - `thresholds` with neither `warn` nor `critical`.
  - A limit that is not finite.
  - With both set: `warn >= critical` when `worse = "higher"`, or `warn <= critical` when `worse = "lower"`.

### Semantics

The browser compares the raw value of each tile, not the rounded number it shows.

| `worse` | Critical | Warning | OK |
|---|---|---|---|
| `"higher"` | value `>= critical` | value `>= warn` | otherwise |
| `"lower"` | value `<= critical` | value `<= warn` | otherwise |

- A limit counts as crossed when the value reaches it, so with `critical = 1` the value `1` is Critical.
- With only `warn` set, a tile is OK or Warning. With only `critical`, it is OK or Critical.
- Neutral: a Panel with no `thresholds` shows its tiles as today, with no label and no bar. A tile whose value is `null` ("No data") has no level. A Panel with no data has no tile, so no level either.
- Every tile of a grouped Panel gets its own level from the same limits.

### Tile visual states

```
+-- li.tile.tile-critical --+
|| route=/orders            |   group label, only with `by`
|| Critical                 |   level label
|| 1.18 s                   |   number, then unit
+---------------------------+
 ^ bar: 0.25rem on the left, in the level colour, clipped by the tile's rounded corners
```

| State | Class on `li.tile` | Level label | Bar |
|---|---|---|---|
| Neutral (no thresholds, or `null` value) | none | none | none |
| OK | `tile-ok` | "OK" in `--color-ok` | `--color-ok` |
| Warning | `tile-warn` | "Warning" in `--color-sev-warn` | `--color-sev-warn` |
| Critical | `tile-critical` | "Critical" in `--color-sev-error` | `--color-sev-error` |

- Level label: `<span class="tile-level">` after the group label and before the value, `--text-small`, `--weight-bold`, `--font-sans`, sentence case. It is real text, not an icon, so the README rule "text labels instead of icons" holds.
- Bar: painted in the tile's own background, `background: linear-gradient(90deg, var(--level) var(--space-1), var(--color-surface) 0)` on the level classes. It takes no space, so neutral and level tiles keep the same padding and their numbers line up. Do not use an inset `box-shadow`: at the rounded corners the browser anti-aliases the background and the shadow separately, and the surface colour shows as a faint hairline outside the bar (#200). Do not give neutral tiles a transparent border: forced colours would paint it.
- The number and unit keep `--color-text` and `--color-text-muted`. Only the label and the bar carry colour, so the number keeps its 15.2 / 13.3 contrast.
- The tile background stays `--color-surface` in every state. No tinted backgrounds, which would need their own contrast pairs.
- Loading, error and no-data states of the card are unchanged. On a range change the old tiles keep their level at `opacity: 0.6` until the new values replace them.
- Focus and disabled: tiles have no control, so nothing new.

### Tokens

One new token in `README.md`: `--color-ok`, light `#17753a`, dark `#6dd58c`. The severity tokens give amber and red. `--color-series-6` (lime) is not reused: series colours mean "slot N", not "fine".

| Pair (on the tile's `--color-surface`) | Light | Dark | Needs |
|---|---|---|---|
| `--color-ok` "OK" | 5.2 | 9.0 | 4.5 |
| `--color-sev-warn` "Warning" | 6.2 | 8.8 | 4.5 |
| `--color-sev-error` "Critical" | 5.9 | 7.2 | 4.5 |
| The same three as the bar (UI component) | 5.2 / 6.2 / 5.9 | 9.0 / 8.8 / 7.2 | 3 |

Measured with WCAG 2.1 relative luminance against `--color-surface` (`#f3f4f6` light, `#1d2026` dark). Also used: `--space-1`, `--text-small`, `--weight-bold`, `--font-sans`.

### Forced colours and high contrast

With `forced-colors: active` (Windows high contrast), the browser drops the normal bar: it removes box shadows and every background image that is not `url()`, gradients included (#198). A `forced-colors` rule draws the bar as a left border instead, because forced colours keep borders and only replace their colour:

```css
@media (forced-colors: active) {
  :is(.tile-ok, .tile-warn, .tile-critical) {
    border-left: var(--space-1) solid CanvasText;
    padding-left: calc(var(--space-3) - var(--space-1));
  }
}
```

- The rule comes after the normal bar rule in `dashboards.css`, so it wins at equal specificity over `.tile`'s padding.
- The padding loses exactly the border width, so the content of a level tile starts `--space-3` from the tile edge, like a neutral tile. Numbers stay aligned and nothing shifts.
- `CanvasText` is the system text colour, so the bar has the text contrast against `Canvas`. Do not use `Highlight`: it means selection. Every level gets the same bar. The bar says "this tile has a status"; the label text says which one.
- The level label needs nothing extra. The browser paints it in `CanvasText`, and it stays apart from the group label by its font (sans, where the group label is mono) and its own line.
- The border follows the tile's rounded corners, so the forced-colours bar curves at its ends, unlike the clipped normal bar. This is expected.
- Neutral tiles get no border, in every mode.
- Do not set `forced-color-adjust: none` on tiles or on a pseudo-element. The border is shorter and lets the user's palette decide the colour.

### Accessibility

- A screen reader reads a tile in order: group label, level, value. For example "route=/orders", "Critical", "1.18 s".
- Tiles are still not live regions. The page status line, written once per load, adds the count of tiles not OK when there is one: "3 panels, last 6 hours. 1 critical, 2 warning. Times are in Europe/Paris." With no Warning or Critical tile it reads as today.
- Colour is never the only cue: each level has its own word.

### Number formatting fix

A value just under 10,000 that rounds up must show `10 k`, not `10000`. Today `9999.6` rounds to `10000` in the tile path for 1,000 to 9,999. `fmt` has the same flaw: it picks the `k`, `M`, `G` prefix from the unrounded value, so `999999` shows `1000 k` in charts and tiles. Fix it in `fmt`: round to 3 significant digits first, then pick the prefix from the rounded value. The tile path rounds to a whole number first and uses `fmt` when the result is 10,000 or more.

| Value | Shows |
|---|---|
| 9999.4 | `9999` |
| 9999.6 | `10 k` |
| 999999 | `1 M` (tiles and charts) |
| 1234 | `1234` |
| 12345 | `12.3 k` |

### Copy

| Element | Text |
|---|---|
| Level labels | OK, Warning, Critical |
| Status line addition | "{n} critical, {m} warning." Leave out a part that is 0. |
| Config errors (prefixed with the Dashboard name and Panel number) | "thresholds are only allowed on value panels" / "thresholds need warn or critical" / "warn must be below critical when higher is worse" / "warn must be above critical when lower is worse" / "warn and critical must be finite numbers" |

### Verifying dark mode and forced colours

Contrast numbers are not enough; look at the tiles. Use a config with three value Panels whose limits put one tile in each level, plus one Panel without thresholds. Then:

1. In Playwright, call `page.emulateMedia({ colorScheme: "dark" })` and take a screenshot of the tile row. Repeat with `"light"`.
2. Call `page.emulateMedia({ forcedColors: "active" })` (Chromium) and check that each level label is still readable, each level tile has the left border bar, and the neutral tile has no bar or border. In both colour schemes, at 320 px and 1280 px.
3. By hand: Chrome DevTools, Rendering panel, "Emulate CSS media feature prefers-color-scheme" and "Emulate CSS media feature forced-colors".

The `design-reviewer` runs steps 1 and 2 and attaches the screenshots to the PR.

### Affected surfaces

Hints for the architect: `Panel::Value` and `validate_dashboards` in `telemetry`'s `dashboard` module (a `thresholds` field on value Panels only, so `Value` probably stops sharing `TimeseriesPanel`), `deploy/config.example.toml` and `docs/install.md` (example), `dashboards.js` (`KINDS.value`: level per tile, status line counts), `dashboards.css` (`.tile-level`, three level classes), `app.css` (`--color-ok` in both themes), `charts.js` (`fmt`), `README.md` (token and contrast rows, done with this spec).

### UI acceptance criteria

1. A value Panel without `thresholds` looks as it did before this story: no label, no bar.
2. With `warn = 0.5`, `critical = 1`: `0.4` shows "OK" with a green bar, `0.5` "Warning" with an amber bar, `1` and `3` "Critical" with a red bar.
3. With `worse = "lower"`, `warn = 20`, `critical = 5`: `30` is OK, `20` Warning, `5` Critical.
4. Each tile of a grouped Panel has its own level. A `null` tile shows "No data" and no level.
5. The level label sits between the group label and the number and is read in that order by a screen reader.
6. Light and dark screenshots show the label colours and bars from the token table.
7. With forced colours on, every level is still identifiable from its text, every OK, Warning and Critical tile shows a `CanvasText` left bar `--space-1` wide, no neutral tile shows a border, and numbers in neutral and level tiles start at the same offset from the tile edge. With forced colours off, no tile has a border.
8. `9999.6` shows `10 k`, `9999.4` shows `9999`, `999999` shows `1 M`.
9. A config with `thresholds` on a `timeseries` Panel, or with `warn` and `critical` in the wrong order, fails at startup with the message above.
10. The status line reports Critical and Warning counts once per load.
11. The asset tests pass (budget, no `innerHTML`, no inline style, no em dash).

### Open questions

1. Stakeholder call, blocking only the config shape. Proposed: two named limits, `warn` and `critical`, plus `worse = "higher" | "lower"`. The alternative is an ordered list of steps (Grafana style), which allows more levels and bands like "bad if too high or too low". Two limits cover the brief, and steps can be added later without breaking this shape.
2. Not blocking. Levels compare the raw value, so with `critical = 1` a value of `0.9996` shows `1` but is OK. Proposed: keep the raw comparison, it is the true value.
3. Not blocking. The tile does not show the limits. A hint like "Critical at 1 s or more" would help a new reader but adds text to every tile. Proposed: leave it out.
4. Not blocking. "OK" shows on every tile that has thresholds. Proposed: keep it, so "has thresholds and is fine" differs from "has no thresholds".

## Worst tiles first

Story #199. In a value Panel with `thresholds`, the tiles are ordered by level: Critical, then Warning, then OK, then tiles with no level (a `null` value, "No data"). Inside one level, tiles keep the order the API returns them (first seen). It is a stable sort, so the same data gives the same order on every load.

- The level is the one from "Semantics" in "Thresholds on value tiles". With thresholds, every tile with a value has a level, so "no level" means a `null` value only.
- A Panel without `thresholds` keeps the API order. Its tiles have no level, so the same stable sort leaves them as they are. A Panel without `by` has one tile, so nothing moves.
- A tile can move to another place after a range change or Update charts, when its level changes. That is the point of the story. No animation, no highlight on the moved tile.
- Accessibility: the DOM order is the visual order, so a screen reader reads the worst tile first. No `order` or `flex-direction` CSS: sort the elements. Tiles hold no control, so a move never takes focus away. No new announcement: the status line already gives the Critical and Warning counts once per load.
- No new token, class or copy.

UI acceptance criteria:

1. A grouped Panel with `warn = 0.5`, `critical = 1` and Groups in API order `a=0.4`, `b=null`, `c=3`, `d=0.6`, `e=2` shows `c`, `e`, `d`, `a`, `b`.
2. A grouped Panel without `thresholds` shows its tiles in API order.
3. The same order is in the DOM, not only on screen.

Open question: not blocking. Inside a level, the tiles keep the API order, not the worst value first (for example the highest latency first). Proposed: keep the API order, which is stable from one load to the next. Sort by value later if operators ask.

## Page states

| State | What the user sees | Status line | Focus |
|---|---|---|---|
| Loading definitions | Nothing under the `<h1>` | "Loading dashboards…" | unchanged |
| List, some Dashboards | The list | "2 dashboards." / "1 dashboard." | unchanged |
| List, zero Dashboards | Notice "No dashboards yet" / "Dashboards are defined in the tinyobserve config file. See the commented example in deploy/config.example.toml, then reload tinyobserve." | empty | unchanged |
| Unknown `name` | Notice "Dashboard not found" / "No dashboard is named {name} in the config. It may have been renamed." plus the "All dashboards" link | empty | unchanged |
| Definitions failed | Error panel `role="alert"`, heading "Can't load the dashboards", the shared sentence for the response, "Try again" | "The dashboards did not load." | panel heading |
| Panels loading | Cards as above | "Loading 3 panels…" | unchanged |
| All Panels done | Cards | "3 panels, last 6 hours. Times are in Europe/Paris." (custom: "between {range}") | unchanged |
| Some Panels failed | Cards | "2 of 3 panels loaded. 1 did not load." | unchanged |
| Dashboard with zero Panels | "All dashboards", the `<h1>`, then the notice "No panels" / "This dashboard has no panels yet. Add one in the config file." No range form: no Variable, Time range, From, To or Update charts. | empty | unchanged |

The status line is written once when the last Panel finishes, not per Panel, so a screen reader hears one message. A new range aborts every Panel query still running.

Focus and disabled: README outline everywhere. Nothing is disabled; Update charts stays enabled during loading and restarts the load.

## Steady layout

Design for #189, "Keep the Dashboard page steady while it loads". A card keeps its height from the moment it is drawn, through loading, until its content arrives, so the cards below it do not move. It changes no copy, colour or component.

### Reserved body height

Each card has one body under its title (or its logs header). Exactly one of these is visible in it: the loading line, the "No data" notice, the error panel, or the content (chart region, tiles, log list). Whichever is visible gets `min-height: var(--reserve)`. `--reserve` is a local property set in `dashboards.css` on `.panel`, built only from existing tokens:

| Kind | `--reserve` | What it equals |
|---|---|---|
| `timeseries` | `calc(var(--chart-height) + 2 * var(--text-small) * var(--leading) + 2 * var(--target) + 4 * var(--space-3))` | A one-line chart with a unit: unit hint, chart, "Latest values", one legend row, "Show data as a table", and the four `--space-3` gaps between them. Follows `--chart-height` (15rem narrow, 20rem wide). |
| `value` | `calc(var(--text-value) * var(--leading) + 2 * var(--space-2))`, plus `calc(var(--text-small) * var(--leading) + var(--space-1))` when the Panel has `by`, and the same again when it has `thresholds` | One tile as it will look: number line, group label line, level line. The card knows `by` and `thresholds` when it is built, so it gets a class `lines-N` with N the number of those two it has (0, 1 or 2). |
| `logs` | `var(--chart-height)` | Room for the empty notice or the error panel. |

- The loading line is the `.status` text at the top of the reserved body, `--color-text-muted`, no box or skeleton. The rest of the body is empty `--color-bg`.
- On timeseries and logs cards the notice and the error panel fit inside the reserve. On a value card they are taller than one tile, so a value Panel whose first result is empty or failed grows once.
- Range or Variable change: the previous content stays in place at `opacity: 0.6` and the loading line does not show, so nothing is added above it. `aria-busy="true"` and the page status line ("Loading 3 panels…") carry the loading state. When the previous state was empty or failed, the notice or error panel stays, dimmed, until the new result.
- Grid rows already stretch both cards of a row to the taller one; this is unchanged.
- Below 48rem the page status line reserves two lines while a Dashboard has Panels, so the summary replacing "Loading N panels…" does not move the cards. A third line, for example a long time zone name, can still grow once.
- Try again announces "Loading 1 panel…" in the page status line. The summary replaces it when the Panel finishes.

What can still grow, once, when content first arrives: a chart with more than one line (one legend row each, up to 8, plus "N more lines"), wrapped legend or readout text at 320 px, more than one tile row, a logs list longer than the reserve, a value card whose first result is No data or an error. Cards below fill in later in config order, so they are usually still loading when this happens. A later reload keeps the old height and does not move.

### Dashboard with no Panels

The range form is hidden as a whole (`form.filters`, with the Variable field). The view shows "All dashboards", the `<h1>`, and the "No panels" notice directly under it, where the range row would be. Copy unchanged: "No panels" / "This dashboard has no panels yet. Add one in the config file." The status line is empty. Opening another Dashboard that has Panels shows the form again.

### Logs Panel time after a resize

Logs Panel rows use the same rule as the logs page and as a fresh load: `rowTime()` with the viewport query `(min-width: 48rem)`, not the card width (the logs Panel spans the full grid at every width). Every time that query changes, in either direction (window resize, 200% zoom), every row time on the page is rewritten: logs page rows and every logs Panel's rows. The fix belongs in the one existing `matchMedia` change listener, which today rewrites `#logs` only. A Panel row resized to 320 px then shows `HH:MM:SS.mmm` (today) or `MM-DD HH:MM:SS.mmm`, exactly as a fresh load at 320 px, with no horizontal scroll.

### UI acceptance criteria

1. On the timonier Dashboard, first load: a timeseries or logs card's height does not change between its loading line and a one-line chart, a "No data" notice or an error panel. Cards below a one-line chart do not move when it arrives.
2. On a range change, a Variable change or Try again, no loading line appears, and no card moves when the new charts, tiles or log lines arrive, unless their line or tile count changed.
3. A value Panel with `by` and `thresholds` keeps its loading height when its single tile arrives.
4. A Dashboard with zero Panels shows no Variable, Time range, From, To or Update charts, only the back link, the title and the "No panels" notice. Tab goes from All dashboards straight to the end of the page.
5. Load a Dashboard with a logs Panel at 1280 px, resize to 320 px: row times switch to the narrow format and the page has no horizontal scroll. Resize back: the full format returns.
6. The asset tests pass. `dashboards.js` with `dashboards.css` is at 23,579 B of 24,576 B before this work, and #199 spends from the same headroom; if the cap is hit, raise it in the budget test and `README.md` rather than drop a rule. The `app.js` change counts against the always-loaded budget (49,743 B of 61,440 B).

### Open question

1. Not blocking, product owner. Is the remaining first-load growth of multi-line charts and logs lists acceptable for AC1? Reserving room for 8 legend rows or 20 log rows would stop it but leave large empty areas in most cards. Proposed: accept it.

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

## Panel alignment (#200)

Three cosmetic rules, found in the reviews of #184 and #185. Layout by kind does not change.

| Defect | Root cause | Rule | Smallest change |
|---|---|---|---|
| Value cards side by side have different heights | `.tile-row` in `dashboards.css` sets `align-items: flex-start`, so each card is only as tall as its tiles | Cards on one flex line stretch to the tallest; content stays top-aligned through `.panel { align-content: start }` | Delete `align-items: flex-start;` from `.tile-row` (saves bytes) |
| Faint hairline at the rounded corners of a tile with thresholds | `:is(.tile-ok, .tile-warn, .tile-critical)` paints the bar as `box-shadow: inset`; the shadow and the `--color-surface` background are anti-aliased separately along the `--radius` curve, so the surface colour bleeds out | The bar is one layer with the background, so a single clip edge | Replace the `box-shadow` with `background: linear-gradient(90deg, var(--level) var(--space-1), var(--color-surface) 0)` (about +30 B) |
| Log times keep the wide format after a resize to narrow | `rowTime()` in `app.js` picks the format at render time; the `matchMedia("(min-width: 48rem)")` change listener rewrites only `$("logs")`, the logs page list, not Logs Panels | Every `<time>` built by `row()` follows the `48rem` breakpoint live | None: shipped with #189, see "Logs Panel time after a resize" |

No new tokens, no `style=`, no change to loading or skeleton states. Net cost to `dashboards.js` + `dashboards.css`: about 11 B.

States to check:

- 1280 px, light and dark: a row of value Panels where one has a `by` group (two tiles) and one has a single tile. Both cards have the same outer height; titles and tiles sit at the top; empty space is at the bottom of the shorter card. A lone card on a wrapped line keeps its own height.
- 1280 px: a tile in each of OK, Warning and Critical. Zoom to 400% on a corner: the bar meets the rounded edge with no lighter or darker line between bar and edge. Neutral tiles look unchanged and numbers in neutral and level tiles line up.
- 1280 px, then resize to 320 px without reloading: Logs Panel times change from `YYYY-MM-DD HH:MM:SS.mmm` to `HH:MM:SS.mmm` (today) or `MM-DD HH:MM:SS.mmm`, and back on widening. The logs page still does the same.
- 320 px: value cards are full width, one per line, so equal height does not apply; no hairline on tiles; log times in the narrow format on first load.
- Forced colours: the left-border bar from "Forced colours and high contrast", level label readable.

## Out of scope

Thresholds on `timeseries` Panels, the Variable (#186, see "Variable" below), auto-refresh, editing in the browser, a layout setting, and a link from a Panel to the metrics page with its Query filled in. The layout leaves room for full-width Panels and a Variable control in the range row. The `logs` Panel is specified below (story #184).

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
| > 14:03:27.512 ERROR         |
| timonier                     |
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
- The list: `<ol class="logs">` as on the logs page. Inside the card the card padding (`--space-3`) is its only inset. Rows keep the logs page grid at 48rem and up; below it they wrap as in "Narrow row and large text". The list gets a 1 px `--color-border` top line so it reads as separate from the header.
- The end note: `<p class="muted">`, `--text-small`, shown only when `next_cursor` is not `null` and at least one line is shown.

### Line row anatomy

One row per log, built by `row(log)` from `app.js`, with the logs page look and behavior:

1. Chevron, `aria-hidden`, "▸" closed and "▾" open, `--color-text-muted`.
2. Time, `<time datetime>` in local time: `YYYY-MM-DD HH:MM:SS.mmm` wide; `HH:MM:SS.mmm` narrow for today, `MM-DD HH:MM:SS.mmm` otherwise. The switch is at `48rem`, the page breakpoint, and follows the viewport live: crossing it rewrites every rendered time, on the logs page and in every Logs Panel, without a reload. `--font-mono`, `--text-small`, `--color-text-muted`.
3. Severity badge from `README.md`, text label always present.
4. Service, `--font-sans`, ellipsis; "(no service)" muted when absent.
5. Message, `--font-mono`, `--text-small`: one line with ellipsis wide, 3 lines clamped narrow (see "Narrow row and large text"); "(no message)" muted for a `null` body; compact JSON for other bodies.

The row is a `<summary>` in a `<details>`. Enter, Space or a click expands it to the full message and the three attribute groups. "Open trace" works when the line has a trace ID and carries the Dashboard range (it reads the same range field). One change for the Panel: the detail group headings ("Log attributes", "Resource attributes", "Details") are `<h3>` inside a Panel, because the Panel title is the `<h2>`. On the logs page they stay `<h2>`.

Lines come newest first, as the API returns them, 20 at most. There is no "Load older logs" button and no line count.

### Narrow row and large text

Fix for #197. Below 48rem the Panel row is a wrapping flex row instead of the logs page grid, so each field keeps its own width and moves to the next line when it does not fit. The rules live in `dashboards.css`. They are scoped to `.panel .logs`, so the logs page and `app.css` do not change.

Amended by #301: the logs page row uses the same rules, so they move from `dashboards.css` (`.panel .logs ...`) to `app.css` (`.logs ...`) unchanged. See "Narrow row and large text" in `logs-page.md`. Step 5 of the check below no longer applies to the logs page at 320 px.

- `summary`: `display: flex; flex-wrap: wrap; row-gap: var(--space-1)`. The base `gap: var(--space-2)`, `align-items: baseline`, padding, `min-height: var(--target)` and fonts from `app.css` still apply.
- Chevron: `width: 1ch`.
- Time: `max-width: calc(100% - 1ch - var(--space-2))`, `white-space: normal`. It always stays on the first line next to the chevron. When it is wider than that line it wraps, first at its space (`MM-DD` / `HH:MM:SS.mmm`), then anywhere (`overflow-wrap: anywhere` from `body`).
- Severity badge: unchanged, never wraps inside.
- Service: unchanged. `.svc` already has `overflow: hidden` and an ellipsis, so it shrinks to the line. It sits on the first line when its full name fits, otherwise on its own line, cut with an ellipsis only when it is longer than the whole line.
- Message: `flex-basis: 100%`, always on its own line(s), 3 lines then ellipsis (the existing `.msg` clamp). Check that the clamp still works as a flex item.
- Open row: the summary stays clamped; the `.detail` `<pre>` below shows the full message, wrapped (`pre-wrap`, `overflow-wrap: anywhere`), with no inner or page scroll.
- 48rem and up: unchanged (the logs page five-column grid, one-line message). The #189 time format switch is unchanged.

Expected result, summary content width at 320 px:

| Text size | Width | Lines in a collapsed row |
|---|---|---|
| 100% | about 238 px | `> time ERROR` + service (or all on one line for a short name), then message up to 3: 5 lines at most, about 125 px |
| 200% | about 158 px (about 9 mono characters) | `> time` (time on 2 lines), `ERROR`, service, message up to 3: 7 lines at most, under 360 px (a previous-day row, `MM-DD HH:MM:SS.mmm`, under 400 px) |

Accessibility: WCAG 1.4.4 and 1.4.10. At 320 px and at any text size up to 200%, no field is 0 px wide or clipped except the service ellipsis and the message clamp, whose full text is one Enter away in the open row. No horizontal scroll. The summary stays one focus stop with the README outline and at least `--target` high; reading order (chevron, time, severity, service, message) matches the DOM. No new tokens and no new colour pair.

Verify in Playwright with the "Checkout errors" Panel of the Checkout Dashboard, its response replaced by a today row with a 60-character service name and a 10 KB one-line message, and a row from two days ago:

1. Viewport 320 x 640, then set the root font size with `page.evaluate(() => (document.documentElement.style.fontSize = "200%"))`; the CSP blocks injected style tags (rem doubles, the 48rem media query still reads 768 px, so the narrow layout applies). Repeat at 100%.
2. For every `.panel .logs summary`: `time` and `.svc` have a width over 0, `time.scrollWidth <= time.clientWidth`, the row height is under 360 px at 200% (under 140 px at 100%) and under 400 px for the previous-day row, and `.msg` is at most 3 lines high.
3. `document.documentElement.scrollWidth <= innerWidth`.
4. Open the 10 KB row: the `.detail pre` holds the full text and `pre.scrollWidth <= pre.clientWidth`; the page still has no horizontal scroll.
5. At 1280 px, a Panel row and a logs page row look the same as before the change (screenshot compare); the logs page at 320 px is unchanged.

### Link to the logs page

The href is `/` plus the logs page URL parameters that `readUrl()` already restores:

| Panel value | Parameter |
|---|---|
| Dashboard range | `range`, plus `from` and `to` for custom (`rangeParams()`) |
| `service` | `service` |
| `min_severity` | `severity` (same values, `trace` to `fatal`) |
| `text` | `text` |
| each attribute | one `attr` per key, or `qattr` when the line starts with a double quote |

Each line is written so the logs page reads back the same key and JSON type (see `typed()`). A key is put in double quotes when it contains `=`, starts or ends with spaces, or starts with `"`. Numbers and booleans as is, an Int as exact digits even above 2^53 and a whole Double with `.0` (`http.status_code=500`, `ratio=1.0`, `ok=true`); a string in double quotes when it would otherwise read as a number or boolean, when it already starts and ends with a quote (`code="500"`), or when it has leading or trailing whitespace (`qattr="flag=checkout.v2"=" on "`); any other string as is (`http.route=/api/orders`). Unset query fields add no parameter.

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
- `deploy/config.example.toml`, and `CONTEXT.md` ("`timeseries`, `value` and `logs` are built").
- Budgets: `dashboards.js` with `dashboards.css` stay under 24 KiB (14,220 B today); any `app.js` change counts against the always-loaded 60 KB.

### UI acceptance criteria

1. A `logs` Panel spans the full grid width in both layouts, with its title as `<h2>` and "Open in Logs" next to it.
2. It lists at most 20 lines matching its service, minimum severity, text and attributes inside the Dashboard range, newest first. The request body has `limit: 20` and no `cursor`.
3. Each row looks like a logs page row (time, severity label, service, message) and expands to the same details, with `<h3>` group headings.
4. With zero matches the card shows "No logs found" and the real range. A failing search shows "Can't load these logs" with Try again, which reruns only this Panel.
5. The end note shows when `next_cursor` is not `null` and lines are shown; otherwise it does not. There is no load button and no count.
6. "Open in Logs" opens `/` with `range` (and `from`, `to`), `service`, `severity`, `text` and one `attr` (or `qattr`) per attribute, key and value quoted when needed. The logs page form shows those values and its first results are the Panel's lines. A string attribute that looks like a number keeps its quotes and still matches.
7. Changing the Dashboard range reloads the Panel and updates the link's range.
8. Keyboard alone reaches the link, each row and Try again with a visible outline. No horizontal scroll at 320 px or 200% zoom with a 10 KB message.
9. The asset tests pass: budgets, no `innerHTML`, no inline style, no em dash, no external host.

### Dependencies

Existing: `row()`, `between()`, `failure()`, `errorMessage()`, `rangeParams()`, `readUrl()`, `typed()`, `post()`, the `.logs` and `.sev` styles, the Panel card, queue and status line. Must land with this story: the `logs` Panel kind in the config and in the definitions response.

### Open questions

1. Not blocking. The limit of 20 is a design default: 20 rows of 44 px fill about one laptop screen. Change it if the operator wants more.
2. Resolved by #196. An attribute key that contains `=`, or a string value with leading or trailing spaces, now round-trips: the link quotes it and sends the line as `qattr`.

## Variable

Design for story #186, "Filter every Panel of a Dashboard with a Variable". A Dashboard has at most one Variable: one attribute and a fixed list of values. The page shows it as a native `<select>` in the range row. The chosen value filters every Panel's Query, and the URL keeps it. Anything not said here works as for the range field.

Job: when I check a service on its Dashboard, I want to switch every Panel to one environment at once, so I compare production and staging without keeping two Dashboards.

### Config and API shape

Proposed, for the architect to confirm:

```json
{"name": "timonier", "title": "timonier overview", "range": "6h",
 "variable": {"attribute": "deployment.environment", "values": ["production", "staging"]},
 "panels": []}
```

- `variable` is optional. Without it the page shows no Variable field and nothing below applies.
- `values` has at least one item. Items are scalars, like Panel `attributes`, so a number stays a number in the Query. The first item is the default. No value discovery: the list is exactly what the config says.
- Filtering: before a Panel runs, its Query gets `attributes[attribute] = value`. All three kinds (`timeseries`, `value`, `logs`) take it the same way. Recommended: the config check rejects a Panel that already sets the Variable's attribute (see Open questions).

### Flow

1. The operator opens a Dashboard that has a Variable. The page reads `var` from the URL. If it is missing or not equal to the text of one of the values, the page uses the first value. There is no error for an unknown value.
2. The page writes `var` to the URL with the same `history.replaceState` call that writes `range`, so `/dashboards?name=timonier&range=6h&var=production`. The URL always carries `var`, even for the default, like `range`.
3. Every Panel runs with the value, as in step 4 of the main flow.
4. The operator picks another value. On `change`, every Panel reloads at once (the same `reload()` as a preset range change: abort, `aria-busy`, status line, queue). No button press is needed.
5. Exits: as in the main flow. Reload, Back after a reload, and a shared link all show the same value.

### Layout

The field goes in the `.filters` row, first, before Time range.

```
wide (48rem and up):
| deployment.environment   Time range                                 |
| [production        v]    [Last 6 hours v]  [Update charts]          |

narrow (below 48rem), 320 px:
| deployment.environment       |
| [production              v]  |
| Time range                   |
| [Last 6 hours            v]  |
| [      Update charts       ] |
```

- Markup: `<div class="field field-range">` holding `<label for="dashboard-var">` and `<select id="dashboard-var">`, inserted before `range-field` in the form. Reusing `field-range` gives `order: 1` in both layouts and the 12rem width in the wide one, with no new layout CSS. Nothing in the JS selects by the `field-range` class (only by the `range-field` ID), so sharing it is safe.
- One `<option>` per value, in config order. The option text and the URL value are the value as text (`String(value)`). The option value can be its index, so the typed value is read back from the config.
- The field is built on `open()` and removed on `render()`, so a Dashboard without a Variable, the list view and "Dashboard not found" never show a stale field.
- 320 px: `.field select` is already `width: 100%`. A long attribute name in the label must wrap instead of overflowing: one rule, `.field-range label { overflow-wrap: anywhere; }`. Long values are cut by the native select, which is fine. No horizontal scroll at 320 px or 200% zoom.

### States

| State | What the operator sees |
|---|---|
| Several values | The select with the URL value or the first value selected. |
| One value | The same select with one option, enabled. It still names the filter that applies to every Panel. |
| `var` in the URL not in the list | The first value is selected and the URL is rewritten to it. No notice. |
| Loading (after open or a change) | The select stays enabled. Panels show their loading state and the status line says "Loading N panels…". A second change aborts the first load, as the range does. |
| Panels empty or failed | Per Panel, as today. The empty sentence does not name the Variable; the select above shows it. |
| No Variable in the config | No field. The range row looks as it does today. |
| Focus | The README outline from `.field select`. |

### Accessibility

- Native `<select>` with a visible `<label for>` whose text is the attribute name, for example "deployment.environment". No placeholder, no extra ARIA.
- Focus order: All dashboards, Variable, Time range, (From, To), Update charts, then the Panels.
- Keyboard: the browser's own select keys. A change reloads like the range select does, and the status line announces "Loading N panels…" then the summary once.
- Contrast: label `--color-text` on `--color-bg`, control as every `.field select`. No new colour pairing.

### Tokens

None new. The field uses the existing `.field` and `.field select` rules (`--space-1` gap, `--target` height, `--space-2` `--space-3` padding, `--color-border`, `--radius`, `--text-base`). The one new rule above uses no token.

### Copy

- Label: the attribute name from the config, as is.
- Options: each value as text.
- No new status, notice or error text.

### "Open in Logs"

The logs Panel link carries the Variable as one more `attr` (or `qattr`), built from the same filtered Query, so `logsParams()` quotes it the same way: `/?range=6h&service=timonier&attr=deployment.environment=production`. `reload()` already rewrites the link hrefs, so a Variable change updates them. The header nav links (Logs, Metrics, Traces) carry the range only, as today.

### Byte budget

`dashboards.js` (17,229 B) plus `dashboards.css` (3,608 B) is 20,837 B today against the 24 KiB cap (24,576 B), so 3,739 B are left. The value Panel thresholds work in flight spends from the same headroom. This design should cost about 600 to 800 B of JS (build the field, read and write `var`, merge the attribute in one place shared by the three kinds) and under 50 B of CSS. Native `<select>` and existing classes keep it there. If the cap is still hit after thresholds land, raise it in the budget test and in `README.md` rather than cutting accessibility.

### Affected surfaces

Hints for the architect to verify:

- `telemetry` Dashboard config: an optional `variable` with `attribute` and a non-empty `values` list; the definitions response carries it; `deploy/config.example.toml` shows one.
- `dashboards.js`: `open()` builds the field and reads `var`; `render()` removes it; `reload()` writes `var` with the range; one helper adds the attribute to `p.panel.query` for `metricData()`, `logs()` and `logsParams()`.
- `dashboards.css`: the label wrap rule.
- `CONTEXT.md`: the Variable is built.

### UI acceptance criteria

1. A Dashboard with a Variable shows a select labelled with its attribute name, first in the range row, in both layouts.
2. On open with no `var` in the URL, the first value is selected, the URL gets `var=<first value>`, and every Panel's request body has that attribute.
3. Picking another value reloads every Panel at once, with the new attribute in each request, and updates `var` in the URL. Reload and a shared link keep it.
4. A `var` that is not in the list selects the first value and the URL is rewritten to it, with no error.
5. With one value, the select shows that one option and the filter applies.
6. A Dashboard without a Variable shows no field; opening one after the other never leaves a stale field.
7. "Open in Logs" carries one `attr` (or `qattr`) per attribute, key and value quoted when needed, including keys that contain `=` and values with leading or trailing whitespace. The logs page shows the same lines as the Panel.
8. Keyboard alone reaches the select with a visible outline; a screen reader reads the attribute name as its label.
9. No horizontal scroll at 320 px or 200% zoom, even with a 40 character attribute name.
10. The asset tests pass: `dashboards.js` with `dashboards.css` under 24 KiB, no `innerHTML`, no inline style, no em dash, no external host.

### Dependencies

Existing: the `.filters` row, `.field`, `.field-range`, `reload()`, `logsParams()`, `rangeParams()`, the Panel queue and status line. Must land with this story: the `variable` config field and its place in the definitions response.

### Open questions

1. Not blocking. A Panel that sets the Variable's attribute itself conflicts with the Variable. Recommended: the config check rejects it at startup with a clear message. Fallback if the architect prefers: the Variable value wins.
2. Not blocking. The URL key is `var`. With at most one Variable this is enough; a second Variable would need a key per attribute.

Out of scope: more than one Variable, an "All" option, value discovery from stored data, and carrying the Variable in the header nav links.
