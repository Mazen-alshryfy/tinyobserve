"use strict";

const FLAG = "tinyobserve.signedIn";
const JSON_HEADERS = { "Content-Type": "application/json" };
const RANGES = { "15m": 900, "1h": 3600, "6h": 21600, "24h": 86400, "7d": 604800, "31d": 2678400 };
const SEVERITIES = [[21, "FATAL"], [17, "ERROR"], [13, "WARN"], [9, "INFO"], [5, "DEBUG"], [1, "TRACE"]];
const TZ = Intl.DateTimeFormat().resolvedOptions().timeZone;
const SESSION_ENDED = "Your session has ended. Enter the token again.";
const NETWORK_ERROR = "Can't reach tinyobserve. Check your connection, then try again.";
const SEARCH_SLOW = "The search took too long. Try a shorter time range or add a filter.";
const BUSY_SENTENCES = {
  "search timed out": SEARCH_SLOW,
  "storage read timed out": SEARCH_SLOW,
  "too many requests in flight": "The server is busy with other searches. Try again in a moment.",
  "query timed out": "The query took too long. Try a shorter time range, a larger step or a filter.",
  "storage is not available":
    "The storage is not available. Check that tinyobserve is running correctly, then try again.",
};

const $ = (id) => document.getElementById(id);
const MAX_RANGE = 31 * 86400 * 1000;
const ROW_CAP = 5000;
const PAGE = { "/metrics": "metrics", "/traces": "traces", "/dashboards": "dashboards" }[location.pathname] || "logs";
const TITLES = { signin: "Sign in", logs: "Logs", metrics: "Metrics", traces: "Traces", dashboards: "Dashboards" };
const state = { names: null, metrics: [], ran: false, controller: null, services: new Set(), query: null, last: null, cursor: null, count: 0, loading: false };

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

const STEPS = [60, 120, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400];
const AGG = {
  avg: "Average", min: "Min", max: "Max", last: "Last value", sum: "Sum",
  rate: "Rate per second", p50: "p50 (median)", p95: "p95", p99: "p99",
};
const BY_KIND = {
  gauge: ["avg", "min", "max", "last", "sum"],
  counter: ["rate", "last"],
  updowncounter: ["last", "avg", "min", "max", "sum", "rate"],
  histogram: ["p95", "p50", "p99"],
};

function autoStep(rangeSec) {
  const least = Math.max(60, rangeSec / 200);
  return STEPS.find((step) => step >= least) ?? STEPS[STEPS.length - 1];
}

function alignStart(start, end, step) {
  const down = Math.floor(start / step) * step;
  return end - down > MAX_RANGE ? Math.ceil(start / step) * step : down;
}

function aggregationsFor(kind) {
  return Object.hasOwn(BY_KIND, kind) ? BY_KIND[kind] : Object.keys(AGG);
}

function stepLabel(seconds) {
  const [n, unit] =
    seconds % 86400 === 0 ? [seconds / 86400, "day"]
    : seconds % 3600 === 0 ? [seconds / 3600, "hour"]
    : seconds % 60 === 0 ? [seconds / 60, "minute"]
    : [seconds, "second"];
  return `${n} ${unit}${n === 1 ? "" : "s"}`;
}

function flag(value) {
  try {
    if (value === undefined) return localStorage.getItem(FLAG) === "1";
    if (value) localStorage.setItem(FLAG, "1");
    else localStorage.removeItem(FLAG);
  } catch (err) {
    return false;
  }
}

function showView(name) {
  $("signin-view").hidden = name !== "signin";
  $("logs-view").hidden = name !== "logs";
  $("metrics-view").hidden = name !== "metrics";
  $("traces-view").hidden = name !== "traces";
  $("dashboards-view").hidden = name !== "dashboards";
  document.title = TITLES[name] + " · tinyobserve";
}

function showSignin(notice) {
  state.controller?.abort();
  state.names?.abort();
  state.tags?.abort();
  window.routeTraces?.reset();
  window.routeDashboards?.reset();
  showView("signin");
  $("signin-notice").hidden = !notice;
  $("signin-notice").textContent = notice || "";
  $("token").focus();
}

function fieldError(input, error, message) {
  error.hidden = !message;
  error.textContent = message || "";
  const hint = (input.dataset.hint ??= input.getAttribute("aria-describedby") || "");
  const described = message ? [hint, error.id].filter(Boolean).join(" ") : hint;
  if (described) input.setAttribute("aria-describedby", described);
  else input.removeAttribute("aria-describedby");
  if (message) input.setAttribute("aria-invalid", "true");
  else input.removeAttribute("aria-invalid");
}

async function signIn(event) {
  event.preventDefault();
  const input = $("token");
  const button = $("signin-button");
  if (button.dataset.busy) return;
  const fail = (message) => {
    fieldError(input, $("token-error"), message);
    input.focus();
    input.select();
  };
  fieldError(input, $("token-error"), "");
  if (!input.value) return fail("Error: Enter a token.");
  button.dataset.busy = "1";
  button.textContent = "Signing in…";
  try {
    const response = await fetch("/api/session", {
      method: "POST",
      headers: JSON_HEADERS,
      credentials: "same-origin",
      body: JSON.stringify({ token: input.value }),
    });
    if (response.status === 401) {
      fail("Error: That token was not accepted. Check it against api.tokens in the tinyobserve config.");
    } else if (!response.ok) {
      fail("Error: " + NETWORK_ERROR);
    } else {
      flag(true);
      input.value = "";
      showView(PAGE);
      $(PAGE + "-title").focus();
      if (PAGE === "logs") search();
      else if (PAGE === "metrics") startMetrics();
      else if (PAGE === "traces") startTraces();
      else startDashboards();
    }
  } catch (err) {
    fail("Error: " + NETWORK_ERROR);
  } finally {
    delete button.dataset.busy;
    button.textContent = "Sign in";
  }
}

async function signOut() {
  state.controller?.abort();
  state.tags?.abort();
  const response = await fetch("/api/session", { method: "DELETE", credentials: "same-origin" }).catch(() => null);
  if (!response?.ok) {
    setStatus("Can't sign out. Check your connection, then try again.");
    return;
  }
  flag(false);
  $("logs").replaceChildren();
  showSignin("You are signed out.");
}

function pad(number, width = 2) {
  return String(number).padStart(width, "0");
}

function clock(date) {
  const time = [date.getHours(), date.getMinutes(), date.getSeconds()].map((n) => pad(n)).join(":");
  return time + "." + pad(date.getMilliseconds(), 3);
}

function day(date) {
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

function rowTime(date) {
  if (window.matchMedia("(min-width: 48rem)").matches) return day(date) + " " + clock(date);
  const today = day(date) === day(new Date());
  return (today ? "" : day(date).slice(5) + " ") + clock(date);
}

function millis(nanos) {
  return Number(BigInt(nanos) / 1000000n);
}

function utc(nanos) {
  const iso = new Date(millis(nanos)).toISOString().slice(0, 19);
  return iso + "." + pad(BigInt(nanos) % 1000000000n, 9) + "Z";
}

function severity(log) {
  const number = log.severity_number;
  if (number < 1) return [(log.severity_text || "UNSET").toUpperCase().slice(0, 5), "trace"];
  const label = (SEVERITIES.find(([from]) => number >= from) || SEVERITIES[0])[1];
  return [label, label.toLowerCase()];
}

function pretty(value) {
  return typeof value === "string" ? value : JSON.stringify(value, null, 2);
}

function valueNode(value) {
  if (value instanceof Node) return value;
  if (value !== null && typeof value === "object") return el("pre", "", pretty(value));
  return document.createTextNode(String(value));
}

function group(title, pairs) {
  const list = el("dl");
  for (const [key, value] of pairs) {
    list.append(el("dt", "", key));
    const term = el("dd");
    term.append(valueNode(value));
    list.append(term);
  }
  const box = document.createDocumentFragment();
  box.append(el("h2", "", title));
  if (pairs.length) box.append(list);
  else box.append(el("p", "muted", "None"));
  return box;
}

function entries(object) {
  return Object.keys(object || {})
    .sort()
    .map((key) => [key, object[key]]);
}

const realId = (id, size) => new RegExp(`^[0-9a-f]{${size}}$`, "i").test(id) && !/^0+$/.test(id);

function traceValue(log) {
  const id = log.trace_id;
  if (!realId(id, 32)) return id;
  const link = el("a", "", "Open trace");
  const params = rangeParams($("range").value, $("from").value, $("to").value);
  link.href = `/traces?${params}#trace=${id}${realId(log.span_id, 16) ? "&span=" + log.span_id : ""}`;
  const box = el("span");
  box.append(id, " ", link);
  return box;
}

function details(log) {
  const stamp = (nanos) => day(new Date(millis(nanos))) + " " + clock(new Date(millis(nanos))) + " (" + utc(nanos) + ")";
  const info = [["Time", stamp(log.time_unix_nano)]];
  if (log.observed_time_unix_nano !== "0") info.push(["Observed time", stamp(log.observed_time_unix_nano)]);
  info.push(["Severity", `${log.severity_text} (${log.severity_number})`]);
  if (log.scope_name || log.scope_version) info.push(["Scope", `${log.scope_name} ${log.scope_version}`.trim()]);
  if (log.trace_id) info.push(["Trace ID", traceValue(log)]);
  if (log.span_id) info.push(["Span ID", log.span_id]);
  if (log.flags) info.push(["Flags", log.flags]);

  const box = el("div", "detail");
  box.append(el("pre", "", log.body === null ? "(no message)" : pretty(log.body)));
  box.append(group("Log attributes", entries(log.attributes)));
  box.append(group("Resource attributes", entries(log.resource_attributes)));
  box.append(group("Details", info));
  return box;
}

function row(log) {
  const date = new Date(millis(log.time_unix_nano));
  const [label, level] = severity(log);
  const service = log.resource_attributes && log.resource_attributes["service.name"];
  if (service !== undefined) state.services.add(String(service));

  const time = el("time", "", rowTime(date));
  time.setAttribute("datetime", date.toISOString());
  const chev = el("span", "chev");
  chev.setAttribute("aria-hidden", "true");
  const svc = service === undefined ? el("span", "svc muted", "(no service)") : el("span", "svc", String(service));
  let message;
  if (log.body === null) message = el("span", "msg muted", "(no message)");
  else message = el("span", "msg", (typeof log.body === "string" ? log.body : JSON.stringify(log.body)).replace(/\s*[\r\n]+\s*/g, " "));

  const summary = el("summary");
  summary.append(chev, time, el("span", "sev sev-" + level, label), svc, message);
  const item = el("details");
  item.append(summary, details(log));
  const li = el("li");
  li.append(item);
  return li;
}

function suggestServices() {
  const list = $("services");
  list.replaceChildren(
    ...[...state.services].sort().map((name) => {
      const option = el("option");
      option.value = name;
      return option;
    }),
  );
}


function typed(text) {
  if (text === "true" || text === "false") return text === "true";
  if (/^-?\d+(\.\d+)?$/.test(text)) return Number(text);
  const quoted = /^"(.*)"$/.exec(text);
  return quoted ? quoted[1] : text;
}

function parseAttrs(text) {
  const attrs = Object.create(null);
  const lines = text.split("\n");
  for (let i = 0; i < lines.length; i++) {
    if (!lines[i].trim()) continue;
    const at = lines[i].indexOf("=");
    const key = at < 0 ? "" : lines[i].slice(0, at).trim();
    if (!key) return { error: i + 1 };
    attrs[key] = typed(lines[i].slice(at + 1).trim());
  }
  return { attrs };
}

function attrLines() {
  return $("attributes").value.split("\n").map((line) => line.trim()).filter(Boolean);
}

function updateSummary() {
  const count = attrLines().length;
  $("more-summary").textContent = count ? `More filters (${count} active)` : "More filters";
}

function local(ms) {
  const date = new Date(ms);
  return day(date) + "T" + clock(date).slice(0, 8);
}

function syncRange() {
  const custom = $("range").value === "custom";
  $("custom-range").hidden = $("range-hint").hidden = !custom;
  if (custom) $("range").setAttribute("aria-describedby", "range-hint");
  else $("range").removeAttribute("aria-describedby");
  if (custom && !$("from").value) {
    const [from, to] = state.last || [Date.now() - RANGES["1h"] * 1000, Date.now()];
    $("from").value = local(from);
    $("to").value = local(to);
  }
}

const nanos = (ms) => (BigInt(ms) * 1000000n).toString();

const checker = (invalid) => (id, message) => {
  fieldError($(id), $(id + "-error"), message);
  invalid.push($(id));
};

function readCommon(bad) {
  for (const id of ["from", "to", "attributes"]) fieldError($(id), $(id + "-error"), "");
  let start;
  let end;
  if ($("range").value === "custom") {
    const [from, to] = [$("from").value, $("to").value];
    if (!from) bad("from", "Error: Enter a date and time.");
    if (!to) bad("to", "Error: Enter a date and time.");
    if (from && to) {
      [start, end] = [new Date(from).getTime(), new Date(to).getTime()];
      if (!(start < end)) bad("to", "Error: To must be after From.");
      else if (end - start > MAX_RANGE) bad("to", "Error: The range can be at most 31 days.");
    }
  } else {
    end = Date.now();
    start = end - (RANGES[$("range").value] || RANGES["1h"]) * 1000;
  }
  const parsed = parseAttrs($("attributes").value);
  if (parsed.error) {
    $("more-filters").open = true;
    bad("attributes", `Error: Line ${parsed.error} needs the form key=value.`);
  }
  return { start, end, attrs: parsed.attrs };
}

function readFilters() {
  const invalid = [];
  const { start, end, attrs } = readCommon(checker(invalid));
  if (invalid.length) {
    invalid[0].focus();
    return null;
  }
  const body = { start_unix_nano: nanos(start), end_unix_nano: nanos(end) };
  const service = $("service").value.trim();
  if (service) body.service = service;
  if ($("severity").value) body.min_severity = $("severity").value;
  if ($("text").value) body.text = $("text").value;
  if (Object.keys(attrs).length) body.attributes = attrs;
  return body;
}

function rangeParams(range, from, to) {
  const params = new URLSearchParams({ range });
  if (range === "custom") {
    params.set("from", from);
    params.set("to", to);
  }
  return params;
}

function customOk(from, to) {
  const [start, end] = [new Date(from).getTime(), new Date(to).getTime()];
  return start < end && end - start <= MAX_RANGE;
}

function updateNav() {
  const params = rangeParams($("range").value, $("from").value, $("to").value);
  for (const link of document.querySelectorAll(".pages a")) {
    if (link.dataset.page === PAGE) link.setAttribute("aria-current", "page");
    else link.search = link.dataset.page === "dashboards" ? "" : params;
  }
}

function snapshot() {
  const params = rangeParams($("range").value, $("from").value, $("to").value);
  for (const id of ["service", "severity", "text"]) {
    const value = id === "service" ? $(id).value.trim() : $(id).value;
    if (value) params.set(id, value);
  }
  for (const line of attrLines()) params.append("attr", line);
  return params;
}

function readUrl() {
  const params = new URLSearchParams(location.search);
  for (const [id, fallback] of [["range", "1h"], ["from", ""], ["to", ""], ["service", ""], ["severity", ""], ["text", ""]]) {
    const value = params.get(id);
    if (value === null) continue;
    $(id).value = value;
    if ($(id).value !== value) $(id).value = fallback;
  }
  if ($("range").value === "custom") {
    if (!customOk($("from").value, $("to").value)) {
      $("range").value = "1h";
      $("from").value = $("to").value = "";
    }
  }
  const attrs = params.getAll("attr").filter((line) => !parseAttrs(line).error);
  $("attributes").value = attrs.join("\n");
  $("more-filters").open = attrs.length > 0;
}

function setStatus(text) {
  $(PAGE === "logs" ? "status" : PAGE + "-status").textContent = text;
}

function showError(sentence, more) {
  if (more) {
    $("more-error-text").textContent = sentence;
    $("load-button").hidden = $("end-note").hidden = true;
    $("more-error-panel").hidden = false;
    $("more-retry-button").focus();
    return;
  }
  $("logs").replaceChildren();
  state.count = 0;
  state.cursor = null;
  $("more").hidden = true;
  $("error-text").textContent = sentence;
  $("error-panel").hidden = false;
  setStatus("The search did not work.");
  $("error-heading").focus();
}

async function errorMessage(response) {
  try {
    return (await response.json()).error || "";
  } catch (err) {
    return "";
  }
}

async function failure(response, noun = "search") {
  const message = await errorMessage(response);
  if (response.status === 503 && BUSY_SENTENCES[message]) return BUSY_SENTENCES[message];
  if (response.status === 400) return `The server refused the ${noun}: ${message}.`;
  return `The server could not run the ${noun}. Check the tinyobserve logs, then try again.`;
}

function between(startNano, endNano) {
  const start = new Date(millis(startNano));
  const end = new Date(millis(endNano));
  const hm = (date) => clock(date).slice(0, 5);
  return day(start) === day(end) && day(end) === day(new Date())
    ? `${hm(start)} and ${hm(end)} today`
    : `${day(start)} ${hm(start)} and ${day(end)} ${hm(end)}`;
}

function render(data, body, more) {
  const rows = data.logs.map(row);
  if (more) $("logs").append(...rows);
  else $("logs").replaceChildren(...rows);
  state.count = (more ? state.count : 0) + rows.length;
  state.cursor = data.next_cursor;
  suggestServices();

  const capped = state.count >= ROW_CAP;
  const hasMore = state.cursor !== null && !capped;
  const hadFocus = document.activeElement === $("load-button");
  $("more").hidden = !state.count && state.cursor === null;
  $("load-button").hidden = !hasMore;
  $("load-button").textContent = "Load older logs";
  $("more-error-panel").hidden = true;
  $("end-note").hidden = hasMore;
  $("end-note").textContent =
    capped && state.cursor !== null
      ? "5,000 logs loaded. Narrow the time range or filters to see older ones."
      : "No older logs in this range.";
  if (hadFocus && !hasMore) $("end-note").focus();

  if (!rows.length && state.cursor !== null) {
    setStatus("No more matches in this stretch. Older logs may still match.");
  } else if (state.count) {
    const noun = state.count === 1 ? "log" : "logs";
    setStatus(`Showing ${state.count} ${noun}, newest first. Times are in ${TZ}.`);
  } else {
    const range = between(body.start_unix_nano, body.end_unix_nano);
    $("empty-text").textContent = `Nothing matches these filters between ${range}. Try a wider time range or remove a filter.`;
    $("empty-notice").hidden = false;
    setStatus("No logs found.");
  }
}

async function post(url, body, signal) {
  const send = () =>
    fetch(url, {
      method: "POST",
      headers: JSON_HEADERS,
      credentials: "same-origin",
      body: JSON.stringify(body),
      signal,
    });
  const response = await send();
  if (response.status !== 503) return response;
  const wait = Math.min(Number(response.headers.get("retry-after")) || 1, 5);
  await new Promise((done) => setTimeout(done, wait * 1000));
  return send();
}

async function search(more = false) {
  const body = more ? { ...state.query, cursor: state.cursor } : readFilters();
  if (!body || (more && (state.loading || state.cursor === null))) return;
  const url = more ? null : snapshot();
  state.controller?.abort();
  const controller = new AbortController();
  state.controller = controller;
  state.loading = true;
  const logs = $("logs");
  if (more) {
    $("more-error-panel").hidden = true;
    $("load-button").hidden = false;
    $("end-note").hidden = true;
    $("load-button").textContent = "Loading…";
  } else {
    logs.setAttribute("aria-busy", "true");
    $("empty-notice").hidden = $("error-panel").hidden = true;
    setStatus("Searching…");
  }
  try {
    const response = await post("/api/logs/search", body, controller.signal);
    if (response.status === 401) {
      showSignin(flag() ? SESSION_ENDED : "");
      return;
    }
    showView("logs");
    if (!response.ok) return showError(await failure(response), more);
    const data = await response.json();
    if (!more) {
      state.query = body;
      state.last = [millis(body.start_unix_nano), millis(body.end_unix_nano)];
      history.replaceState(null, "", "?" + url);
      updateNav();
    }
    render(data, body, more);
  } catch (err) {
    if (controller.signal.aborted) return;
    showView("logs");
    showError(NETWORK_ERROR, more);
  } finally {
    if (state.controller === controller) {
      state.loading = false;
      logs.setAttribute("aria-busy", "false");
    }
  }
}

const STEP_HINT = "Use a step at least as long as the collection interval, often 1 minute.";
const AGG_ERROR = "Error: This metric can't use this aggregation (server said: {}). Pick another one.";
const FIELD_ERRORS = [
  ["needs a sum metric", "agg", AGG_ERROR],
  ["need a histogram metric", "agg", AGG_ERROR],
  ["support only p50", "agg", AGG_ERROR],
  ["too many steps", "step", "Error: Too many points. Pick a larger step."],
  ["too many groups", "by", "Error: More than 100 groups. Remove a key or add an attribute filter."],
];

function hint(input, text) {
  const note = $(input.id + "-hint");
  note.hidden = !text;
  note.textContent = text;
  input.dataset.hint = text ? note.id : "";
  if (input.hasAttribute("aria-invalid")) return;
  if (text) input.setAttribute("aria-describedby", note.id);
  else input.removeAttribute("aria-describedby");
}

function rangeSpan() {
  if ($("range").value !== "custom") {
    const end = Date.now();
    return [end - (RANGES[$("range").value] || RANGES["1h"]) * 1000, end];
  }
  const [from, to] = [$("from").value, $("to").value];
  return from && to && customOk(from, to) ? [new Date(from).getTime(), new Date(to).getTime()] : null;
}

function updateAuto() {
  const span = rangeSpan();
  $("step").options[0].textContent = span ? `Auto (${stepLabel(autoStep((span[1] - span[0]) / 1000))})` : "Auto";
}

function descriptor(name) {
  const hits = state.metrics.filter((metric) => metric.name === name);
  return hits.length === 1 ? hits[0] : null;
}

function syncAgg(want = $("agg").value) {
  const list = aggregationsFor(descriptor($("name").value.trim())?.kind);
  const select = $("agg");
  if (select.length !== list.length || list.some((value, i) => select.options[i].value !== value)) {
    select.replaceChildren(...list.map((value) => Object.assign(el("option", "", AGG[value]), { value })));
  }
  select.value = list.includes(want) ? want : list[0];
  hint($("step"), select.value === "rate" ? STEP_HINT : "");
}

function showNotice(heading, text = "") {
  $("notice-heading").textContent = heading;
  $("notice-text").textContent = text;
  $("metrics-notice").hidden = !heading;
}

function onRange() {
  updateNav();
  if (PAGE !== "metrics") return;
  updateAuto();
  loadNames();
}

const counts = new Map();
const list = $("metric-list");
const [summary, , listHint, table] = list.children;

function renderMetricList() {
  const bySeries = $("metric-sort").value === "series";
  const [metric, series] = table.tHead.rows[0].cells;
  metric.ariaSort = bySeries ? null : "ascending";
  series.ariaSort = bySeries ? "descending" : null;
  const params = rangeParams($("range").value, $("from").value, $("to").value);
  const body = table.tBodies[0];
  body.replaceChildren();
  for (const [name, count] of [...counts].sort((a, b) => bySeries && b[1] - a[1] || a[0].localeCompare(b[0]))) {
    params.set("name", name);
    const row = body.insertRow();
    row.insertCell().append(Object.assign(el("a", "", name), { href: `/metrics?${params}` }));
    row.insertCell().textContent = count.toLocaleString("en-US");
  }
}

async function loadNames() {
  const span = rangeSpan();
  if (!span) return true;
  state.names?.abort();
  const controller = new AbortController();
  state.names = controller;
  state.metrics = [];
  $("metric-names").replaceChildren();
  list.hidden = false;
  table.hidden = true;
  summary.textContent = "Loading metrics…";
  let failed = false;
  let truncated = false;
  try {
    const body = { start_unix_nano: nanos(span[0]), end_unix_nano: nanos(span[1]) };
    const response = await post("/api/metrics/names", body, controller.signal);
    if (response.status === 401) {
      showSignin(flag() ? SESSION_ENDED : "");
      return false;
    }
    failed = !response.ok;
    if (!failed) {
      const data = await response.json();
      state.metrics = data.metrics;
      truncated = data.truncated;
    }
  } catch (err) {
    if (controller.signal.aborted) return false;
    failed = true;
  }
  if (controller.signal.aborted) return false;
  showView("metrics");
  counts.clear();
  for (const { name, series } of state.metrics) counts.set(name, (counts.get(name) || 0) + series);
  $("metric-names").replaceChildren(...[...counts.keys()].map((name) => Object.assign(el("option"), { value: name })));
  const n = counts.size;
  list.hidden = !n;
  listHint.hidden = !truncated;
  summary.textContent = truncated
    ? "First 1,000 metrics in this time range"
    : `${n.toLocaleString("en-US")} metric${n === 1 ? "" : "s"} in this time range`;
  renderMetricList();
  table.hidden = false;
  hint(
    $("name"),
    failed
      ? "Suggestions are not available right now. You can still type a metric name."
      : truncated
        ? "Showing the first 1,000 names. Type the full name if yours is missing."
        : "",
  );
  syncAgg();
  if (!state.ran && !$("name").value.trim()) {
    const none = !failed && !state.metrics.length;
    showNotice(
      "Pick a metric",
      none
        ? "No metrics were stored in this time range. Check that the collector sends metrics, or pick a wider range."
        : "Choose a metric and select Show chart.",
    );
  }
  return true;
}

function readQuery() {
  const invalid = [];
  const bad = checker(invalid);
  for (const id of ["name", "agg", "step", "by"]) fieldError($(id), $(id + "-error"), "");
  const { start, end, attrs } = readCommon(bad);
  const name = $("name").value.trim();
  if (!name) bad("name", "Error: Enter a metric name.");
  const manual = Number($("step").value);
  let step = manual;
  let from;
  if (start !== undefined) {
    step = manual || autoStep((end - start) / 1000);
    from = alignStart(start, end, step * 1000);
    if (Math.ceil((end - from) / (step * 1000)) > 1000) {
      bad("step", "Error: This step gives more than 1,000 points for this range. Pick a larger step.");
    }
  }
  if (invalid.length) {
    invalid[0].focus();
    return null;
  }
  const by = $("by").value.split(",").map((key) => key.trim()).filter(Boolean);
  const body = {
    name,
    start_unix_nano: nanos(from),
    end_unix_nano: nanos(end),
    step_nanos: nanos(step * 1000),
    aggregation: $("agg").value,
  };
  if (Object.keys(attrs).length) body.attributes = attrs;
  if (by.length) body.by = by;
  const url = rangeParams($("range").value, $("from").value, $("to").value);
  url.set("name", name);
  url.set("agg", body.aggregation);
  if (manual) url.set("step", manual);
  if (by.length) url.set("by", by.join(","));
  for (const line of attrLines()) url.append("attr", line);
  state.last = [start, end];
  const label = (id) => $(id).selectedOptions[0].textContent;
  const when = $("range").value === "custom" ? null : label("range").toLowerCase();
  return { body, url, name, step, by, agg: body.aggregation, aggText: label("agg"), unit: descriptor(name)?.unit ?? "", when, span: [start, end] };
}

function showPanel(sentence) {
  clearChart();
  $("metrics-error-text").textContent = sentence;
  $("metrics-error").hidden = false;
  setStatus("The chart did not load.");
  $("metrics-error-heading").focus();
}

async function queryFailure(response) {
  if (response.status === 400) {
    const message = await errorMessage(response.clone());
    const hit = FIELD_ERRORS.find(([needle]) => message.includes(needle));
    if (hit) {
      fieldError($(hit[1]), $(hit[1] + "-error"), hit[2].replace("{}", () => message));
      setStatus("The chart did not load.");
      $(hit[1]).focus();
      return;
    }
  }
  showPanel(await failure(response, "query"));
}

const LIB_ERROR = "The chart library did not load. Reload the page, then try again.";
let chart = null;
const loaded = {};

function load(src, error) {
  loaded[src] ??= new Promise((done, fail) => {
    const css = src.endsWith(".css");
    const node = el(css ? "link" : "script");
    if (css) node.rel = "stylesheet";
    node[css ? "href" : "src"] = src;
    node.onload = done;
    node.onerror = () => {
      delete loaded[src];
      node.remove();
      fail(error);
    };
    document.head.append(node);
  });
  return loaded[src];
}

const TRACES_ERROR = "The traces page did not load. Reload the page, then try again.";

function startTraces() {
  Promise.all([load("/traces.css", TRACES_ERROR), load("/traces.js", TRACES_ERROR)]).then(
    () => window.routeTraces(),
    () => {
      setStatus(TRACES_ERROR);
      $("traces-status").focus();
    },
  );
}

const DASHBOARDS_ERROR = "The dashboards page did not load. Reload the page, then try again.";

function startDashboards() {
  Promise.all([load("/dashboards.css", DASHBOARDS_ERROR), load("/dashboards.js", DASHBOARDS_ERROR)]).then(
    () => window.routeDashboards(),
    () => {
      setStatus(DASHBOARDS_ERROR);
      $("dashboards-status").focus();
    },
  );
}

function clearChart() {
  chart?.clear();
}

function showResult(data, query) {
  const lines = data.groups.length;
  if (!lines) {
    clearChart();
    const range = between(nanos(query.span[0]), nanos(query.span[1]));
    showNotice("No data", `Nothing recorded for ${query.name} between ${range}. Try a wider time range or remove a filter.`);
    setStatus("No data found.");
    return;
  }
  chart ??= window.makeChart($("chart-region"));
  chart.show(data, query);
  const steps = data.timestamps_unix_nano.length;
  const shown = lines > 8 ? `Showing 8 of ${lines} lines` : `${lines} ${lines === 1 ? "line" : "lines"}`;
  setStatus(`${shown}, ${steps} ${steps === 1 ? "step" : "steps"} of ${stepLabel(query.step)}. Times are in ${TZ}.`);
}

function tagItem(tag) {
  const count = tag.value_count;
  const summary = el("summary");
  summary.append(el("span", "tag-key", tag.key), el("span", "hint", `${tag.kind} attribute, ${count.toLocaleString("en-US")} ${count === 1 ? "value" : "values"}`));
  const head = el("tr");
  for (const title of ["Value", "Series"]) {
    const th = el("th", "", title);
    th.scope = "col";
    head.append(th);
  }
  const table = el("table", "tag-values");
  const thead = el("thead");
  const tbody = el("tbody");
  thead.append(head);
  for (const { value, series } of tag.values) {
    const row = el("tr");
    const text = typeof value === "string" ? value : JSON.stringify(value);
    const cell = el("td", "", text);
    const line = `${tag.key}=${typeof value === "string" ? `"${value}"` : text}`;
    const parsed = parseAttrs(line).attrs;
    const safe = typeof value !== "number" || !Number.isInteger(value) || Number.isSafeInteger(value);
    const keys = parsed && Object.keys(parsed);
    if (value === "") cell.replaceChildren(el("span", "hint", "(empty)"));
    if (safe && keys?.length === 1 && keys[0] === tag.key && parsed[tag.key] === value) {
      const button = el("button", "tag-value");
      button.type = "button";
      button.setAttribute("aria-pressed", "false");
      button.setAttribute("aria-label", `Show only ${tag.key}=${text}`);
      button.dataset.key = tag.key;
      button.dataset.line = line;
      button.append(...cell.childNodes);
      cell.append(button);
      cell.className = "has-button";
    }
    row.append(cell, el("td", "", series.toLocaleString("en-US")));
    tbody.append(row);
  }
  table.append(el("caption", "visually-hidden", `Values of ${tag.key}`), thead, tbody);
  const details = el("details", "more-filters");
  details.append(summary, table);
  if (count > tag.values.length) details.append(el("p", "hint", `and ${count - tag.values.length} more`));
  const item = el("li");
  item.append(details);
  return item;
}

function syncPressed() {
  const attrs = parseAttrs($("attributes").value).attrs;
  for (const button of $("tags-list").querySelectorAll(".tag-value")) {
    const { key, line } = button.dataset;
    button.setAttribute("aria-pressed", String(!!attrs && attrs[key] === parseAttrs(line).attrs[key]));
  }
}

function renderTags(data, name) {
  const items = data.tags.map(tagItem);
  $("tags-list").replaceChildren(...items);
  const total = data.series.toLocaleString("en-US");
  const where = `of ${name} in this time range`;
  $("tags-summary").textContent = !data.series
    ? `No Series ${where}.`
    : items.length
      ? `${total} Series ${where}, ${items.length} ${items.length === 1 ? "tag" : "tags"}.`
      : `${total} Series ${where}. This metric has no tags.`;
  syncPressed();
}

async function runTags(query) {
  state.tags?.abort();
  const controller = new AbortController();
  state.tags = controller;
  const { name, start_unix_nano, end_unix_nano } = query.body;
  $("tags").hidden = false;
  $("tags").setAttribute("aria-busy", "true");
  $("tags-error").hidden = true;
  $("tags-summary").textContent = "Loading tags…";
  $("tags-retry").onclick = () => runTags(query);
  const fail = (sentence) => {
    if (controller.signal.aborted) return;
    $("tags-list").replaceChildren();
    $("tags-summary").textContent = "";
    $("tags-error-text").textContent = sentence;
    $("tags-error").hidden = false;
  };
  try {
    const response = await post("/api/metrics/tags", { name, start_unix_nano, end_unix_nano }, controller.signal);
    if (controller.signal.aborted) return;
    if (response.status === 401) {
      showSignin(flag() ? SESSION_ENDED : "");
      return;
    }
    if (response.status === 400 && (await errorMessage(response.clone())).includes("too many series")) {
      return fail("This metric has too many Series or tag values to list over this range. Pick a shorter range.");
    }
    if (!response.ok) return fail(await failure(response, "query"));
    const data = await response.json();
    if (!controller.signal.aborted) renderTags(data, name);
  } catch (err) {
    if (!controller.signal.aborted) fail(NETWORK_ERROR);
  } finally {
    if (state.tags === controller) $("tags").setAttribute("aria-busy", "false");
  }
}

async function runQuery(tags = true) {
  const query = readQuery();
  if (!query) return;
  state.controller?.abort();
  const controller = new AbortController();
  state.controller = controller;
  state.ran = true;
  showNotice("");
  $("metrics-error").hidden = true;
  $("chart-region").setAttribute("aria-busy", "true");
  setStatus("Loading chart…");
  if (tags) runTags(query);
  try {
    const response = await post("/api/metrics/query", query.body, controller.signal);
    if (response.status === 401) {
      showSignin(flag() ? SESSION_ENDED : "");
      return;
    }
    if (!response.ok) return await queryFailure(response);
    const data = await response.json();
    if (data.groups.length) await Promise.all([load("/uplot.js", LIB_ERROR), load("/charts.js", LIB_ERROR)]);
    if (controller.signal.aborted) return;
    history.replaceState(null, "", "?" + query.url);
    updateNav();
    showResult(data, query);
  } catch (err) {
    if (!controller.signal.aborted) showPanel(typeof err === "string" ? err : NETWORK_ERROR);
  } finally {
    if (state.controller === controller) $("chart-region").setAttribute("aria-busy", "false");
  }
}

async function startMetrics() {
  if (await loadNames()) {
    if ($("name").value.trim()) runQuery();
  }
}

function readMetricsUrl() {
  const params = new URLSearchParams(location.search);
  $("name").value = (params.get("name") || "").trim();
  $("by").value = params.get("by") || "";
  $("step").value = params.get("step");
  if ($("step").value !== params.get("step")) $("step").value = "0";
  syncAgg(params.get("agg") || undefined);
}

function moveFields() {
  $("metrics-form").prepend($("range-field"));
  $("show-button").before($("custom-range"), $("more-filters"));
  $("attributes-hint").textContent =
    "One key=value per line, for example service.name=api. Put a value in quotes to match it as text.";
}

window.matchMedia("(min-width: 48rem)").addEventListener("change", () => {
  for (const time of $("logs").querySelectorAll("time")) time.textContent = rowTime(new Date(time.dateTime));
});
$("tz-name").textContent = TZ;
$("signin-form").addEventListener("submit", signIn);
$("signout-button").addEventListener("click", signOut);
$("metrics-signout-button").addEventListener("click", signOut);
$("traces-signout-button").addEventListener("click", signOut);
$("dashboards-signout-button").addEventListener("click", signOut);
$("search-form").addEventListener("submit", (event) => {
  event.preventDefault();
  search();
});
$("range").addEventListener("change", syncRange);
for (const id of ["range", "from", "to"]) $(id).addEventListener("change", onRange);
$("attributes").addEventListener("input", updateSummary);
$("retry-button").addEventListener("click", () => search());
$("metrics-form").addEventListener("submit", (event) => {
  event.preventDefault();
  runQuery();
});
$("metrics-retry").addEventListener("click", () => runQuery());
$("tags-list").addEventListener("click", (event) => {
  const button = event.target.closest(".tag-value");
  if (!button) return;
  const { key, line } = button.dataset;
  const keep = $("attributes").value.split("\n").filter((row) => row.trim() && (!row.includes("=") || row.slice(0, row.indexOf("=")).trim() !== key));
  if (parseAttrs($("attributes").value).attrs?.[key] !== parseAttrs(line).attrs[key]) keep.push(line);
  $("attributes").value = keep.join("\n");
  $("more-filters").open = true;
  updateSummary();
  syncPressed();
  runQuery(false);
});
$("name").addEventListener("input", () => syncAgg());
$("agg").addEventListener("change", () => syncAgg());
$("metric-sort").addEventListener("change", renderMetricList);
$("load-button").addEventListener("click", () => search(true));
$("more-retry-button").addEventListener("click", () => search(true));
if (PAGE === "logs") {
  readUrl();
  syncRange();
  updateSummary();
  updateNav();
  search();
} else if (PAGE === "traces") {
  readUrl();
  updateSummary();
  syncRange();
  updateNav();
  showView("traces");
  startTraces();
} else if (PAGE === "dashboards") {
  updateNav();
  showView("dashboards");
  startDashboards();
} else {
  moveFields();
  readUrl();
  readMetricsUrl();
  syncRange();
  updateSummary();
  updateNav();
  updateAuto();
  startMetrics();
}
