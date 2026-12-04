# tinyobserve design system

The web UI is static HTML, CSS and plain JavaScript embedded in the binary. There is no framework, no build step and no request to any other host. This file is the whole design system: every screen uses these tokens, components and rules. Feature specs live next to it: `logs-page.md`, `metrics-page.md`, `traces-page.md` and `dashboards-page.md`.

## Constraints

- One HTML page with an always-loaded stylesheet and script (`index.html`, `app.css`, `app.js`), plus per-page assets that load only where they are used: `metrics.js` (the Metrics form, names, query and tags) on `/metrics`, which then loads the vendored chart library `uplot.js` (uPlot, MIT, about 51 KB) and `charts.js` (the chart region: legend, readout, data table, one instance per chart box) after a query returns data, `traces.js` with `traces.css` on `/traces`, and `dashboards.js` with `dashboards.css` on `/dashboards`. The always-loaded files, with `favicon.svg`, stay under 60 KB before compression (61,440 B in the test; 47,223 B today). `metrics.js` has its own cap of 20 KiB (15,188 B today). `charts.js` has its own cap of 12 KiB (8,846 B today). `traces.js` and `traces.css` have their own cap of 40 KiB (37,369 B today). `dashboards.js` and `dashboards.css` have their own cap of 32 KiB together (23,268 B today). They are separate so that logs do not download the Metrics code, and logs and metrics do not download the trace view, as with uPlot. The hard ceiling from story #7 is a few hundred KB.
- No web fonts, icon fonts, images or CDN. Use the system font stacks below and text labels instead of icons.
- No animation and no transition. Nothing needs `prefers-reduced-motion` handling as a result.
- The page works from 320 CSS px wide up to wide desktop screens, and at 200% zoom.
- The UI supports current Firefox and Chrome. Safari and mobile browser engines are not supported (ADR 0028).
- Native HTML first: `<form>`, `<details>`/`<summary>`, `<select>`, `<input type="datetime-local">`, `<datalist>`. Use JavaScript only where HTML cannot do the job.

## Tokens

Declare all tokens as CSS custom properties on `:root`. Set `color-scheme: light dark` on `:root` so native controls and scrollbars follow the theme. The dark values apply inside `@media (prefers-color-scheme: dark)`. There is no manual theme switch.

A raw color, size or spacing value in a rule is a defect. Add a token here first if one is missing.

### Color

| Token | Light | Dark | Use |
|---|---|---|---|
| `--color-bg` | `#ffffff` | `#121418` | Page background, input background |
| `--color-surface` | `#f3f4f6` | `#1d2026` | Header, expanded row, panels |
| `--color-text` | `#1b1e23` | `#e6e8eb` | Body text |
| `--color-text-muted` | `#545b66` | `#a6adb8` | Hints, timestamps, secondary labels |
| `--color-border` | `#7a818c` | `#7b828e` | Input and button borders, dividers |
| `--color-accent` | `#0b57d0` | `#8ab4f8` | Primary button background, links, focus ring |
| `--color-on-accent` | `#ffffff` | `#121418` | Text on `--color-accent` |
| `--color-danger` | `#b3261e` | `#ff8a80` | Error text and error panel border |
| `--color-sev-low` | `#545b66` | `#a6adb8` | TRACE, DEBUG, UNSET labels |
| `--color-sev-info` | `#1d4ed8` | `#93b4ff` | INFO label |
| `--color-sev-warn` | `#8a4b00` | `#f0b45a` | WARN label |
| `--color-sev-error` | `#b3261e` | `#ff8a80` | ERROR label, FATAL badge background |
| `--color-ok` | `#17753a` | `#6dd58c` | OK level of a Dashboard value tile |
| `--color-on-sev-error` | `#ffffff` | `#121418` | FATAL label text |
| `--color-series-1` | `#0b57d0` | `#8ab4f8` | Chart line, slot 1 |
| `--color-series-2` | `#b45309` | `#f0b45a` | Chart line, slot 2 |
| `--color-series-3` | `#0f766e` | `#2dd4bf` | Chart line, slot 3 |
| `--color-series-4` | `#a21caf` | `#f0abfc` | Chart line, slot 4 |
| `--color-series-5` | `#6d28d9` | `#c4b5fd` | Chart line, slot 5 |
| `--color-series-6` | `#4d7c0f` | `#a3e635` | Chart line, slot 6 |
| `--color-series-7` | `#b91c1c` | `#ff8a80` | Chart line, slot 7 |
| `--color-series-8` | `#57534e` | `#d6d3d1` | Chart line, slot 8 |
| `--color-grid` | `#d9dce1` | `#30343c` | Chart grid lines (decorative) |

Measured contrast (WCAG 2.1 relative luminance):

| Pair | Light | Dark |
|---|---|---|
| text on bg / surface | 16.7 / 15.2 | 15.0 / 13.3 |
| text-muted on bg / surface | 6.9 / 6.2 | 8.2 / 7.2 |
| accent on bg / surface | 6.4 / 5.8 | 8.8 / 7.7 |
| on-accent on accent | 6.4 | 8.8 |
| danger on bg / surface | 6.5 / 5.9 | 8.1 / 7.2 |
| sev-low, info, warn, error on surface (lowest) | 5.9 | 7.2 |
| on-sev-error on sev-error | 6.5 | 8.1 |
| ok on surface | 5.2 | 9.0 |
| border on bg / surface (UI component, needs 3:1) | 3.9 / 3.6 | 4.8 / 4.2 |
| series 1 to 8 on surface (lowest) | 4.5 | 7.1 |

Every text pair passes 4.5:1 and every component pair passes 3:1 in both themes. Re-measure if a value changes.

### Typography

| Token | Value |
|---|---|
| `--font-sans` | `system-ui, -apple-system, "Segoe UI", Roboto, "Helvetica Neue", Arial, sans-serif` |
| `--font-mono` | `ui-monospace, SFMono-Regular, Menlo, Consolas, "Liberation Mono", monospace` |
| `--text-base` | `1rem` (body, inputs, buttons) |
| `--text-small` | `0.875rem` (hints, timestamps, attribute tables, badges) |
| `--text-title` | `1.25rem` (page and dialog headings) |
| `--text-value` | `2rem` (the number of a Dashboard value tile) |
| `--leading` | `1.45` |
| `--weight-bold` | `600` |

Inputs, selects and textareas use `--text-base` (16 px). Smaller text makes iOS Safari zoom in on focus. Timestamps, severity badges, attribute values, trace IDs and message bodies use `--font-mono`. Everything else uses `--font-sans`. Sizes are in `rem` so browser text size settings apply.

### Spacing, size and shape

| Token | Value | Use |
|---|---|---|
| `--space-1` | `0.25rem` | Gap inside a badge, between label and hint |
| `--space-2` | `0.5rem` | Gap between inline items, row padding (vertical) |
| `--space-3` | `0.75rem` | Row padding (horizontal), input padding |
| `--space-4` | `1rem` | Gap between form fields, page side padding |
| `--space-5` | `1.5rem` | Gap between page regions |
| `--space-6` | `2rem` | Padding of the sign-in card |
| `--radius` | `0.375rem` | Inputs, buttons, panels, badges |
| `--target` | `2.75rem` (44 px) | Minimum height of buttons, inputs and list rows |
| `--focus-width` | `2px` | Focus outline width |
| `--content-max` | `72rem` | Maximum width of the main column |
| `--chart-height` | `15rem`, `20rem` from `48rem` up | Plot height |
| `--chart-line` | `2px` | Chart line width |
| `--bar-height` | `0.5rem` | Waterfall bar and track height |
| `--bar-min` | `2px` | Minimum waterfall bar width |
| `--indent` | `0.75rem` | Indent per tree level |
| `--indent-cap` | `4`, `16` from `48rem` up | Deepest tree level that still indents (unitless) |

### Breakpoint

There is one breakpoint: `48rem` (768 px). Below it is the narrow layout (phones, and desktops at 200% zoom). At or above it is the wide layout. Write CSS mobile first and add wide-layout rules in `@media (min-width: 48rem)`.

## Components

All components are plain HTML elements with classes. There is no component library.

| Component | Markup | Notes |
|---|---|---|
| Primary button | `<button class="button-primary">` | `--color-accent` background, `--color-on-accent` text, `--weight-bold`. One per view. |
| Secondary button | `<button class="button">` | `--color-bg` background, `--color-text` text, `--color-border` border. |
| Field | `<div class="field">` holding `<label>`, the control, and an optional `<p class="hint" id>` linked through `aria-describedby` | The label is always visible above the control. Never use a placeholder as the label. |
| Field error | `<p class="field-error" id>` after the control, linked through `aria-describedby`, plus `aria-invalid="true"` on the control | Text starts with "Error: " so the meaning does not rely on color. |
| Notice | `<div class="notice">` | Neutral information, `--color-surface` background. |
| Error panel | `<div class="error-panel" role="alert">` | `--color-danger` 2 px left border, `--color-surface` background, a short heading, one sentence, and an optional action button. |
| Status line | `<p class="status" role="status">` | Polite live region for loading and result counts. |
| Severity badge | `<span class="sev sev-error">ERROR</span>` | See the severity rules below. |
| Visually hidden | `.visually-hidden` | Text for screen readers only. |
| Page nav | `<nav aria-label="Pages">` in the header with one `<a>` per page (Logs, Metrics, Traces, Dashboards) | The current page has `aria-current="page"`, `--weight-bold` and a 2 px `--color-accent` bottom border. Wraps to its own header row in the narrow layout. |

States every interactive element must have:

- Hover: buttons darken or lighten through a border change only, no new colors.
- Focus: `outline: var(--focus-width) solid var(--color-accent); outline-offset: 2px` on `:focus-visible`. Never remove an outline without this replacement.
- Disabled: avoid it. Prefer a working control that explains what is wrong when used. If a control must be disabled, use the `disabled` attribute and `opacity: 0.6`, and keep the label readable.

## Severity

Severity always shows as an uppercase text label in `--font-mono`, `--text-small`, a fixed width of 5 characters, so color is never the only cue. Color and weight add a second cue:

| `severity_number` | Label | Style |
|---|---|---|
| 0 | `severity_text` in uppercase, cut to 5 characters, or `UNSET` when empty | `--color-sev-low` |
| 1 to 4 | `TRACE` | `--color-sev-low` |
| 5 to 8 | `DEBUG` | `--color-sev-low` |
| 9 to 12 | `INFO` | `--color-sev-info` |
| 13 to 16 | `WARN` | `--color-sev-warn`, bold |
| 17 to 20 | `ERROR` | `--color-sev-error`, bold |
| 21 to 24 | `FATAL` | Filled badge: `--color-sev-error` background, `--color-on-sev-error` text, bold |

The ranges come from the OpenTelemetry severity numbers. They also match the `min_severity` values the search API accepts.

## Accessibility rules

These are the floor for every screen (WCAG 2.1 AA):

1. Every control has a visible `<label>`. Hints and errors attach through `aria-describedby`.
2. Everything works with a keyboard alone, in visual order, with a visible focus outline.
3. Buttons, inputs and clickable rows are at least `--target` (44 px) high, and at least 44 px wide for buttons.
4. Each view has one `<h1>`. The document `<title>` names the view.
5. Status changes (loading, counts) go to a `role="status"` region. Failures go to a `role="alert"` region or move focus to the error.
6. Never convey meaning by color alone. Errors start with "Error: ", severities have text labels.
7. No horizontal scroll at 320 px wide or at 200% zoom. Long unbroken text (IDs, URLs, JSON) uses `overflow-wrap: anywhere`.
8. Contrast meets the table above in both themes.
9. Add `<meta name="viewport" content="width=device-width, initial-scale=1">`. Never block pinch zoom.
10. Set `<html lang="en">`.

## Writing

- Plain words, short sentences, sentence case for buttons and headings ("Load older logs", not "Load Older Logs").
- Buttons name the action: "Search", "Sign in", "Sign out", "Try again".
- Errors say what failed and what to do next.
- No em dash character anywhere in the UI text.
