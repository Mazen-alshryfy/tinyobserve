# Logs page

Design spec for story #7, "Browse and search logs in a web page". It uses the tokens, components and rules in `README.md`.

## Job

When something in my homelab misbehaves, I want to find the matching logs from my phone or laptop, so I can understand what went wrong without writing API calls by hand.

## What the API gives us

The design follows `POST /api/logs/search` as it exists today:

- Required: `start_unix_nano` (inclusive) and `end_unix_nano` (exclusive). The range must be positive and at most 31 days.
- Optional filters: `service` (exact match on the `service.name` resource attribute, case sensitive), `min_severity` (`trace`, `debug`, `info`, `warn`, `error`, `fatal`; records with severity number 0 never match), `text` (case-insensitive substring of the message body, only matches string bodies), `attributes` (exact match on a log or resource attribute; values are strings, booleans or numbers, and the JSON type matters).
- `limit`: default 100, clamped to 1000. The page uses 100.
- Results come newest first. `next_cursor` is `null` when nothing older matches. A page can hold fewer than `limit` records, or none at all, while `next_cursor` is still set.
- Errors: `401` (plain text), `400` with `{"error": "..."}`, `503` with `Retry-After: 1` and one of "too many requests in flight", "storage is not available", "search timed out", and `500` "search failed".
- Each log has `time_unix_nano` (string), `observed_time_unix_nano`, `severity_number`, `severity_text`, `body` (any JSON value or `null`), `attributes`, `resource_attributes`, `scope_name`, `scope_version`, `trace_id`, `span_id` (hex, may be empty) and `flags`.

There is no endpoint that lists services. The service field therefore stays free text, with suggestions taken from results already loaded.

## Flow

1. The operator opens `/`. The page loads `index.html`, `app.css` and `app.js` from the same server.
2. The page reads filters from the URL query string (see "URL state"), or uses the defaults: last 1 hour, no filters.
3. The page runs the search at once.
   - `401`: show the sign-in view (step 4).
   - Success: show the logs view with results (step 5).
4. Sign-in view. The operator pastes the token and presses Sign in.
   - Accepted: the server sets the cookie. The page shows the logs view and re-runs the search from step 3.
   - Refused: an inline error. The operator corrects the token and tries again.
5. Logs view. The operator changes the time range or filters and presses Search (or Enter in any field). The new search replaces the list and updates the URL.
6. The operator expands a row to read the full message and all attributes.
7. At the end of the list, the operator presses "Load older logs" to fetch the next page with `next_cursor`. Repeat until the range is exhausted.
8. At any time, Sign out ends the session and returns to the sign-in view.

Exits: success (logs found), empty (nothing matches, change filters), blocked (token refused, server unreachable, server error).

## Sign-in

The token is asked once per browser and stored only in an `HttpOnly` cookie. JavaScript never stores the token. It only sends it once to the login endpoint.

The page cannot read an `HttpOnly` cookie, so it learns the session state from the search response: a `401` means "not signed in". To tell a first visit from an expired session, the page keeps one non-secret flag in `localStorage` (`tinyobserve.signedIn = "1"`), set after a successful sign-in and removed on sign out.

### Login endpoint (proposal for the architect)

The design needs these behaviours. ADR 0004 records the cookie details.

- `POST /api/session` with `{"token": "..."}`: `204` and a `Set-Cookie` on success, `401` when the token is not in `api.tokens`.
- `DELETE /api/session`: clears the cookie, `204`.
- Cookie: `HttpOnly`, `SameSite=Strict`, `Path=/api`, `Max-Age` 30 days. `Secure` when the request carries `X-Forwarded-Proto: https` (many homelabs use plain HTTP on a LAN, where a `Secure` cookie would not be stored).
- The search endpoint accepts either the cookie or the existing `Authorization: Bearer` header.
- "Expired" covers both the cookie reaching its `Max-Age` and the token being removed from the config. Both show as a `401` on search.

### Sign-in layout

```
+--------------------------------------+
| tinyobserve                          |   header, no Sign out button
+--------------------------------------+

     +----------------------------+
     | Sign in                    |      h1
     | [notice: session ended]    |      only in the expired / signed out cases
     | Enter an API token ...     |      intro paragraph
     |                            |
     | API token                  |      label
     | [************************] |      input type=password
     | Error: That token was ...  |      field error, only after a refusal
     |                            |
     | [        Sign in         ] |      primary button, full card width
     +----------------------------+
```

The card is centered, `max-width: 24rem`, padding `--space-6` (`--space-4` in the narrow layout), background `--color-surface`, radius `--radius`. Fields and button stack with `--space-4` gaps.

The input is `type="password"`, `name="token"`, `autocomplete="current-password"`, `autocapitalize="off"`, `spellcheck="false"`, `required`. The browser's password manager can then offer to save it.

### Sign-in states

| State | What the operator sees |
|---|---|
| First visit (no flag) | No notice. Focus is in the token input. |
| Session ended (flag set, search returned `401`) | Notice "Your session has ended. Enter the token again." Focus is in the token input. |
| Signed out | Notice "You are signed out." Focus is in the token input. |
| Submitting | Button text changes to "Signing in…" and the button ignores further presses. The input stays editable. |
| Empty submit | Field error "Error: Enter a token." No request is sent. |
| Wrong token (`401`) | Field error "Error: That token was not accepted. Check it against `api.tokens` in the tinyobserve config." The input keeps its value, gets `aria-invalid="true"` and focus, and its text is selected. |
| Too many attempts (`429`, only if the architect adds throttling) | Field error "Error: Too many attempts. Wait a minute, then try again." |
| Server unreachable or other error | Field error "Error: Can't reach tinyobserve. Check your connection, then try again." |
| Success | The sign-in view hides, the logs view shows, the search runs. Focus moves to the logs view `<h1>`. |

## Logs view

### Layout, wide (48rem and up)

```
+------------------------------------------------------------------------+
| tinyobserve   Logs                                        [Sign out]   |  header
+------------------------------------------------------------------------+
| [Skip to results] (visible on focus only)                              |
|                                                                        |
| Time range      Service        Min. severity   Message contains        |
| [Last 1 hour v] [api       ]   [Any        v]  [disk full        ]     |
|                                                                [Search]|
| > More filters                                                         |
|                                                                        |
| Showing 100 logs, newest first. Times are in Europe/Paris.             |  status line
|                                                                        |
| 2026-11-29 14:03:27.512  ERROR  api    connection refused to db:5432…  |  row
| 2026-11-29 14:03:27.401  WARN   api    retrying in 2s                  |  row
| v 2026-11-29 14:03:20.003  INFO  worker  job 42 done                   |  expanded row
|   +------------------------------------------------------------------+ |
|   | job 42 done                                                      | |  full message
|   | Log attributes      job.id        42                             | |
|   | Resource attributes service.name  worker                         | |
|   | ...                                                              | |
|   +------------------------------------------------------------------+ |
| ...                                                                    |
|                         [Load older logs]                              |  footer of list
+------------------------------------------------------------------------+
```

- Header: full width, `--color-surface` background, content constrained to `--content-max`. Left: the product name "tinyobserve" in `--weight-bold` and the `<h1>` "Logs" in `--text-title`. Right: Sign out, a secondary button.
- Main column: `max-width: --content-max`, centered, side padding `--space-4`. Regions are separated by `--space-5`.
- Filter form: a flex row that wraps, gap `--space-4`, fields aligned on their bottom edge. Field widths: time range `12rem`, service `12rem`, severity `10rem`, message `flex: 1 1 16rem`. Search, the primary button, sits at the end of the row. "More filters" is a `<details>` under the row.
- When the time range is "Custom", a second row appears under the first with "From" and "To" (`datetime-local`), each `14rem` wide.
- Rows: one line each, a CSS grid with columns `[time] 23ch [severity] 5ch [service] minmax(6rem, 12rem) [message] 1fr`, gap `--space-3`. The time, severity and service cells do not wrap. The service and message cells are cut with an ellipsis.
- Rows are separated by a 1 px `--color-border` line. Row padding `--space-2` `--space-3`, minimum height `--target`.

### Layout, narrow (below 48rem)

```
+------------------------------+
| tinyobserve Logs  [Sign out] |
+------------------------------+
| Time range                   |
| [Last 1 hour             v]  |
| Service                      |
| [api                      ]  |
| Min. severity                |
| [Any                     v]  |
| Message contains             |
| [disk full                ]  |
| > More filters               |
| [          Search          ] |   full width
|                              |
| Showing 100 logs, newest...  |
|                              |
| > 14:03:27.512 ERROR api     |   row line 1
| connection refused to        |   message, up to 3 lines
| db:5432 after 3 attempts…    |
|------------------------------|
| ...                          |
| [     Load older logs      ] |   full width
+------------------------------+
```

- Fields stack, full width, gap `--space-3`. Search becomes full width at the end of the form.
- "From" and "To" stack under the time range when it is "Custom".
- Each row is a wrapping flex row (see "Narrow row and large text"). At 100% text, line 1 holds chevron, time, severity and service; a service too long for line 1 moves to its own line and is cut with an ellipsis only when wider than that line. The message always starts a new line, wrapped and cut after 3 lines (`line-clamp: 3`, with the `-webkit-` prefixed form).
- In the narrow layout line 1 shows the time without the date (`14:03:27.512`) when the log is from today in local time, and `11-28 14:03:27.512` otherwise. The full date and time is always in the expanded details and in the `datetime` attribute.
- Load older logs is full width.

Nothing in either layout scrolls sideways. Long words, URLs, IDs and JSON use `overflow-wrap: anywhere`.

### Narrow row and large text

Fix for #301. Below 48rem the logs page row uses the rule that #197 made for logs Panel rows: "Narrow row and large text" in `dashboards-page.md`. Read that section for the per-field behaviour; it is not repeated here. The only change for #301 is where the rule lives:

- Move the four rules in the `@media (max-width: 47.99rem)` block of `dashboards.css` (`.panel .logs summary`, `.panel .logs .chev`, `.panel .logs time`, `.panel .logs .msg`) to a new `@media (max-width: 47.99rem)` block in `app.css`, with the selectors `.logs summary`, `.logs .chev`, `.logs time`, `.logs .msg` and the same declarations. Keep the `:has(.panel) > #dashboards-status` rule in `dashboards.css`. Both lists are `<ol class="logs">` with rows built by `row(log)` in `app.js`, so one rule covers both.
- In `app.css`, keep the base `.logs summary` `grid-template-columns` line. It keeps the grid for widths between 47.99rem and 48rem, where neither media query applies. Keep the base `display: grid` and everything else too. The `.msg` `grid-column` rules stay; they are harmless in a flex row.
- 48rem and up: unchanged on both pages. `rowTime()` and the #189 time format are unchanged.
- No new tokens, no new colour pair, no inline style, no JavaScript change.

Expected result on the logs page at 320 px (main padding `--space-4` and row padding `--space-3`, no card, so rows are about 48 px wider than in a Panel at 200%):

| Text size | Summary content width | Collapsed row |
|---|---|---|
| 100% | about 264 px | `> time ERROR service` (a 60-character service on its own line), then message up to 3 lines: under 140 px |
| 200% | about 208 px (about 12 mono characters) | `> time` (2 lines; 3 for `MM-DD HH:MM:SS.mmm`), `ERROR`, service, message up to 3 lines: under 360 px today, under 400 px for an earlier day |

The time still breaks inside the number at 200% text. Where it should break is #302, which this rule does not settle.

Accessibility: WCAG 1.4.4 and 1.4.10, as in the #197 section. At 320 px and any text size up to 200%, time and service are never 0 px wide and the time is never clipped; only the service ellipsis and the message clamp cut text, and the open row shows it in full. No horizontal scroll. The summary stays one focus stop, at least `--target` high, read in DOM order.

### Filters

| Field | Control | Maps to | Notes |
|---|---|---|---|
| Time range | `<select>`: Last 15 minutes, Last 1 hour (default), Last 6 hours, Last 24 hours, Last 7 days, Last 31 days, Custom | `start_unix_nano`, `end_unix_nano` | Relative ranges use "now" when the search runs, including each "Load older logs" request of the same search (the page keeps the start and end of the first page so pages stay consistent). |
| From, To | `<input type="datetime-local" step="1">`, only for Custom | same | Local time. Prefilled with the last range used, so switching to Custom shows something sensible. |
| Service | `<input type="text" list="services">` with a `<datalist>` | `service` | Suggestions are the distinct `service.name` values seen in loaded results during this visit. Empty means any service. Trimmed before sending. |
| Min. severity | `<select>`: Any, Trace and above, Debug and above, Info and above, Warn and above, Error and above, Fatal only | `min_severity` | "Any" sends nothing. |
| Message contains | `<input type="search">` | `text` | Empty sends nothing. Not trimmed (spaces can matter). |
| Attributes (in More filters) | `<textarea rows="3">`, one `key=value` per line | `attributes` | See below. |

Attribute lines: the key is the text before the first `=`, trimmed. A key in double quotes is read up to the closing quote instead: `\"` and `\\` stand for `"` and `\`, and whitespace inside the quotes is kept. Quote a key that contains `=`, starts or ends with spaces, or starts with `"` (`"flag=checkout.v2"=on`). The value is the rest, trimmed, and its type is read this way: `true` and `false` become booleans, a whole number (`200`, `-1`) becomes an Int when it fits 64 bits, a decimal (`1.5`, `1.0`) becomes a Double, text in double quotes becomes the string inside the quotes (so `"200"` searches the string `200`), anything else is a string. Blank lines are ignored.

"More filters" opens by itself on page load when the URL holds attribute filters, so active filters are never hidden. Its summary shows the count when filters are set: "More filters (2 active)".

### Client-side checks

The page checks these before sending, shows a field error, moves focus to the first invalid field, and sends nothing:

| Check | Field | Message |
|---|---|---|
| Custom range with From or To empty | the empty one | "Error: Enter a date and time." |
| From is not before To | To | "Error: To must be after From." |
| Range longer than 31 days | To | "Error: The range can be at most 31 days." |
| Attribute line without `=` or with an empty key | Attributes | "Error: Line 2 needs the form key=value." (with the real line number) |

### URL state

After each successful search the page writes the filters to the query string with `history.replaceState`, so reload and bookmarks keep them. Parameters: `range` (`15m`, `1h`, `6h`, `24h`, `7d`, `31d` or `custom`), `from` and `to` (local `datetime-local` values, only for custom), `service`, `severity`, `text`, and one `attr` per attribute line, or `qattr` when the line starts with a double quote. `attr` is always read with the plain rule (text before the first `=`), so older saved URLs keep their meaning. The token and cursors never go in the URL. Unknown or invalid parameters fall back to the defaults without an error.

### Result rows

The list is an `<ol class="logs" aria-label="Logs, newest first">`. Each item is a `<li>` holding a `<details>`. The `<summary>` is the row. The browser then handles expand, collapse, keyboard and screen reader state with no JavaScript.

Row content, in this order:

1. Time: `<time datetime="2026-11-29T13:03:27.512Z">` showing local time `YYYY-MM-DD HH:MM:SS.mmm` (narrow layout: see above). `--font-mono`, `--text-small`, `--color-text-muted`.
2. Severity badge, as defined in `README.md`.
3. Service: the `service.name` resource attribute, or "(no service)" in `--color-text-muted` when absent. `--text-small`.
4. Message, `--font-mono`, `--text-small`, `--color-text`:
   - string body: the text, with line breaks shown as spaces in the row;
   - `null` body: "(no message)" in `--color-text-muted`;
   - any other body: compact JSON.

Remove the default `<summary>` marker and draw a text chevron instead ("▸" collapsed, "▾" expanded) before the time, in `--color-text-muted`, `aria-hidden="true"`. The open state is also shown by `--color-surface` on the row and its details. Hover on a row: `--color-surface` background.

### Expanded details

Inside the `<details>`, under the summary, a block with `--color-surface` background and padding `--space-3`:

1. Full message: `<pre>` in `--font-mono`, `--text-small`, `white-space: pre-wrap`, `overflow-wrap: anywhere`. Non-string bodies are pretty-printed JSON with 2-space indent.
2. A `<dl>` per group, each with a small heading (`<h2>`, `--text-small`, `--weight-bold`):
   - "Log attributes": from `attributes`, keys sorted.
   - "Resource attributes": from `resource_attributes`, keys sorted.
   - "Details": Time (local, full, and UTC ISO 8601 with nanoseconds, for example `2026-11-29T13:03:27.512345678Z`), Observed time (same format), Severity (`severity_text`, then `severity_number` in parentheses), Scope (`scope_name` and `scope_version`, omitted when both are empty), Trace ID, Span ID (omitted when empty), Flags (omitted when 0).
   - An empty group shows "None".
3. `<dl>` layout: wide, a two-column grid `minmax(8rem, 16rem) 1fr`; narrow, the key above its value. Keys in `--color-text-muted`. Values in `--font-mono`; object and array values as pretty JSON in `<pre>` with the same wrapping rules. All text is selectable so the operator can copy IDs.

Rows expand independently. Several can be open at once. A new search closes them all because the list is replaced.

### Loading older logs

At the end of the list, a secondary button "Load older logs" shows while `next_cursor` is not `null`. It is not infinite scroll: the operator decides when to fetch, and keyboard and screen reader users do not lose their place.

Pressing it sends the same query with `cursor` set. New rows are appended after the existing ones. Focus stays on the button, which stays at the end of the list. The status line updates.

A page with no records but a cursor is normal for this API. The page then keeps the button and the status says "No more matches in this stretch. Older logs may still match."

When `next_cursor` is `null`, the button is replaced by the text "No older logs in this range." in `--color-text-muted`.

To keep a phone responsive, the page stops offering more pages once 5,000 rows are loaded. The button is replaced by "5,000 logs loaded. Narrow the time range or filters to see older ones."

## States

| State | Where | What the operator sees |
|---|---|---|
| Initial load | Logs view | The form with the defaults or the URL values. The status line says "Searching…". The list is empty. |
| Searching (new search) | Logs view | Status "Searching…". The previous list stays visible with `opacity: 0.6` and `aria-busy="true"` on the `<ol>`. Search stays usable: pressing it again cancels the running request (`AbortController`) and starts a new one. |
| Loading older | End of list | The button text changes to "Loading…" and ignores further presses. Existing rows stay as they are. |
| Results | Logs view | Status "Showing 100 logs, newest first. Times are in Europe/Paris." (real count and the browser time zone name). After more pages: "Showing 300 logs, newest first. …" |
| Empty | Logs view | No list. A notice: heading "No logs found", text "Nothing matches these filters between 13:03 and 14:03 today. Try a wider time range or remove a filter." (real range, formatted like the rows). Status "No logs found." |
| Partial | End of list | "Load older logs" present. See "Loading older logs". |
| Exhausted | End of list | "No older logs in this range." |
| Row cap | End of list | "5,000 logs loaded. Narrow the time range or filters to see older ones." |
| Field errors | Form | See "Client-side checks". |
| Session ended | Any request returns `401` | The logs view hides and the sign-in view shows with "Your session has ended". After sign-in the page re-runs the search with the same filters. |
| Server busy (`503`) | Logs view or end of list | The page waits for `Retry-After` (1 s) and retries once, silently. If it fails again, an error panel (see "Error copy"). |
| Other error on a new search | Logs view | The list is cleared. An error panel with a "Try again" button that repeats the same search. Focus moves to the panel heading. |
| Other error on Load older | End of list | Rows stay. An error panel replaces the button, with "Try again" that repeats the same page request. Focus moves to the "Try again" button. |
| Focus | All controls | `README.md` focus outline. On a `<summary>` the outline wraps the whole row. |
| Disabled | None | No control is disabled. Buttons that are busy ignore presses and say so in their text. |

### Error copy

Error panels have a heading and one sentence. The heading is the same for every search error: "The search did not work".

| Cause | Sentence |
|---|---|
| `503` "search timed out" | "The search took too long. Try a shorter time range or add a filter." |
| `503` "too many requests in flight" | "The server is busy with other searches. Try again in a moment." |
| `503` "storage is not available" | "The log storage is not available. Check that tinyobserve is running correctly, then try again." |
| `400` | "The server refused the search: {error from the response}." |
| `500` or unknown status | "The server could not run the search. Check the tinyobserve logs, then try again." |
| Network failure | "Can't reach tinyobserve. Check your connection, then try again." |

## Keyboard and screen reader

Focus order in the logs view: Skip to results, Sign out, Time range, (From, To), Service, Min. severity, Message contains, More filters, (Attributes), Search, the first row, each following row, Load older logs.

- "Skip to results" is the first focusable element, hidden until focused, and moves focus to the status line (`tabindex="-1"`).
- Enter in any text field submits the form. In the attributes textarea, Enter adds a line, as usual.
- Rows: Tab moves between rows, Enter or Space toggles one. Content inside an open row is not focusable, so Tab goes straight to the next row.
- After a new search finishes, focus stays where it was (usually Search). The status line announces the count. The page does not move focus into the list.
- The status line is the only `role="status"` region. It announces "Searching…", then the result sentence. Error panels use `role="alert"`.
- A row's accessible name is its visible text in order, for example "2026-11-29 14:03:27.512 ERROR api connection refused to db:5432". The chevron is hidden from assistive technology.
- `<h1>` per view: "Sign in" and "Logs". Detail group headings are `<h2>`. The document title is "Sign in · tinyobserve" or "Logs · tinyobserve".

## Copy

| Element | Text |
|---|---|
| Sign-in heading | Sign in |
| Sign-in intro | Enter an API token from the tinyobserve config. This browser remembers it for 30 days, so you only enter it once. |
| Token label | API token |
| Sign-in button | Sign in / Signing in… |
| Logs heading | Logs |
| Sign out button | Sign out |
| Skip link | Skip to results |
| Field labels | Time range, From, To, Service, Min. severity, Message contains, Attributes |
| Service hint | Exact service.name. Leave empty for all services. |
| Message hint | Ignores case. Only matches text messages. |
| Attributes hint | One key=value per line, for example http.status_code=500. Put a value in quotes to match it as text. Quote a key that contains =, for example "flag=checkout.v2"=on. |
| Time zone hint (under Time range, Custom only) | In your local time zone, Europe/Paris. |
| Search button | Search |
| More filters summary | More filters / More filters (2 active) |
| Load button | Load older logs / Loading… |
| Retry button | Try again |
| Detail group headings | Log attributes, Resource attributes, Details |

All other copy is in the state, sign-in and error tables above.

## Affected surfaces

Hints for the architect to check against the code:

- A new crate `telemetry-ui` (ADR 0003, issue #7 comment) holding `index.html`, `app.css` and `app.js`, exposing an asset lookup the binary hands to the API listener. Behind a `ui` cargo feature.
- `telemetry-api` server: serve the assets on `GET /`, `/app.css`, `/app.js`; add the session endpoints; accept the cookie on search.
- `telemetry-api` config: maybe a cookie lifetime, if it should be configurable (the design assumes a fixed 30 days).

## UI acceptance criteria

Sign-in:

1. With no cookie, opening `/` shows the sign-in view with focus in the token input and no notice.
2. A wrong token shows the "not accepted" error next to the field, starting with "Error: ", and the input has `aria-invalid="true"`.
3. A correct token shows the logs view with results, without a reload. Reloading the page then shows the logs view directly.
4. After Sign out, the sign-in view shows "You are signed out." and reloading still shows the sign-in view.
5. When the session expires, the next search shows the sign-in view with "Your session has ended".
6. The token never appears in `localStorage`, `sessionStorage`, `document.cookie` or the URL.

Logs view:

7. With a cookie, `/` shows logs from the last hour, newest first, each row showing time, severity label, service and message.
8. Each filter changes the request body as the filter table says, and the URL updates after the search.
9. Reloading a URL with filters restores the same form values and results.
10. Expanding a row with Enter, Space or a click shows the full message, both attribute groups and the details group. Expanding another row leaves the first one open.
11. With more than 100 matching logs, "Load older logs" appends the next page and keeps focus on the button. When the range is exhausted, "No older logs in this range." replaces it.
12. Each client-side check shows its message and sends no request.
13. Each error status from the API shows the matching sentence from "Error copy". A `503` is retried once before the panel shows.
14. An empty result shows the "No logs found" notice with the real range.

Layout and accessibility:

15. At 320 px wide and at 200% zoom on a 1280 px window, no page shows a horizontal scrollbar, including with a 10 KB single-line message and a 64-character trace ID open.
16. In the narrow layout, messages wrap and stop after 3 lines in the row, and show in full when expanded.
16a. At 320 x 640 with the root font size at 100% and then 200%, with a today row holding a 60-character service and a 10 KB one-line message and a row from two days ago: every `#logs summary` has `time` wider than 0, `.svc` wider than twice the row font size, and `time.scrollWidth <= time.clientWidth`; the today row is under 140 px (100%) and under 360 px (200%) high; the earlier-day row is under 140 px (100%) and under 400 px (200%); the 10 KB message is 2.5 to 3.2 line heights; `document.documentElement.scrollWidth <= innerWidth`. Opening the 10 KB row shows the full body in `.detail pre` with no horizontal scroll (#301).
16b. At 1280 px, logs page rows and logs Panel rows look as before #301; logs Panel rows at 320 px keep the #197 results.
17. Every severity shows its text label. Switching the OS theme changes the colors, and every pair in the `README.md` contrast table still passes.
18. The whole flow (sign in, filter, search, expand, load older, sign out) works with the keyboard alone, with a visible focus outline on every stop, in the focus order above.
19. A screen reader announces "Searching…" and then the result count, and announces error panels when they appear.
20. Buttons, inputs and rows are at least 44 px high.
21. The browser network panel shows requests to the page's own origin only, and the three assets add up to under 30 KB before compression.

## Dependencies

- `README.md` tokens and components (new with this story).
- The login and logout endpoints and cookie support on search, described in "Login endpoint". They do not exist yet.
- No new external dependency.

## Out of scope

Charts, traces, live tail and saved searches (story #7). Also left out to stay small: a manual theme switch, copy buttons (text is selectable), "filter by this value" links in the details, and a list of services from the server. Add them when an operator asks.
