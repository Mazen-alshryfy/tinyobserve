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

Reload, `value` and `logs` Panels, thresholds, the Variable, auto-refresh, editing in the browser, a layout setting, and a link from a Panel to the metrics page with its Query filled in. The layout leaves room for full-width Panels, a value tile row and a Variable control in the range row.
