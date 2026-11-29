"use strict";

const FLAG = "tinyobserve.signedIn";
const JSON_HEADERS = { "Content-Type": "application/json" };
const RANGES = { "15m": 900, "1h": 3600, "6h": 21600, "24h": 86400, "7d": 604800, "31d": 2678400 };
const SEVERITIES = [[21, "FATAL"], [17, "ERROR"], [13, "WARN"], [9, "INFO"], [5, "DEBUG"], [1, "TRACE"]];
const TZ = Intl.DateTimeFormat().resolvedOptions().timeZone;
const NETWORK_ERROR = "Can't reach tinyobserve. Check your connection, then try again.";
const BUSY_SENTENCES = {
  "search timed out": "The search took too long. Try a shorter time range or add a filter.",
  "too many requests in flight": "The server is busy with other searches. Try again in a moment.",
  "storage is not available":
    "The log storage is not available. Check that tinyobserve is running correctly, then try again.",
};

const $ = (id) => document.getElementById(id);
const state = { controller: null, services: new Set() };

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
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
  document.title = (name === "signin" ? "Sign in" : "Logs") + " · tinyobserve";
}

function showSignin(notice) {
  state.controller?.abort();
  showView("signin");
  $("signin-notice").hidden = !notice;
  $("signin-notice").textContent = notice || "";
  $("token").focus();
}

function fieldError(input, error, message) {
  error.hidden = !message;
  error.textContent = message || "";
  if (message) {
    input.setAttribute("aria-invalid", "true");
    input.setAttribute("aria-describedby", error.id);
  } else {
    input.removeAttribute("aria-invalid");
    input.removeAttribute("aria-describedby");
  }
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
      showView("logs");
      $("logs-title").focus();
      search();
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
  try {
    await fetch("/api/session", { method: "DELETE", credentials: "same-origin" });
  } catch (err) {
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

function details(log) {
  const stamp = (nanos) => day(new Date(millis(nanos))) + " " + clock(new Date(millis(nanos))) + " (" + utc(nanos) + ")";
  const info = [["Time", stamp(log.time_unix_nano)]];
  if (log.observed_time_unix_nano !== "0") info.push(["Observed time", stamp(log.observed_time_unix_nano)]);
  info.push(["Severity", `${log.severity_text} (${log.severity_number})`]);
  if (log.scope_name || log.scope_version) info.push(["Scope", `${log.scope_name} ${log.scope_version}`.trim()]);
  if (log.trace_id) info.push(["Trace ID", log.trace_id]);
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

function buildBody() {
  const seconds = RANGES[$("range").value] || RANGES["1h"];
  const end = Date.now();
  const nanos = (ms) => (BigInt(ms) * 1000000n).toString();
  const body = { start_unix_nano: nanos(end - seconds * 1000), end_unix_nano: nanos(end) };
  const service = $("service").value.trim();
  if (service) body.service = service;
  if ($("severity").value) body.min_severity = $("severity").value;
  if ($("text").value) body.text = $("text").value;
  return body;
}

function setStatus(text) {
  $("status").textContent = text;
}

function showError(sentence) {
  $("logs").replaceChildren();
  $("error-text").textContent = sentence;
  $("error-panel").hidden = false;
  setStatus("The search did not work.");
  $("error-heading").focus();
}

async function failure(response) {
  let message = "";
  try {
    message = (await response.json()).error || "";
  } catch (err) {
    message = "";
  }
  if (response.status === 503 && BUSY_SENTENCES[message]) return BUSY_SENTENCES[message];
  if (response.status === 400) return `The server refused the search: ${message}.`;
  return "The server could not run the search. Check the tinyobserve logs, then try again.";
}

function render(data, body) {
  $("logs").replaceChildren(...data.logs.map(row));
  suggestServices();
  if (data.logs.length) {
    const noun = data.logs.length === 1 ? "log" : "logs";
    setStatus(`Showing ${data.logs.length} ${noun}, newest first. Times are in ${TZ}.`);
    return;
  }
  const start = new Date(millis(body.start_unix_nano));
  const end = new Date(millis(body.end_unix_nano));
  const hm = (date) => clock(date).slice(0, 5);
  const range =
    day(start) === day(end) && day(end) === day(new Date())
      ? `${hm(start)} and ${hm(end)} today`
      : `${day(start)} ${hm(start)} and ${day(end)} ${hm(end)}`;
  $("empty-text").textContent = `Nothing matches these filters between ${range}. Try a wider time range or remove a filter.`;
  $("empty-notice").hidden = false;
  setStatus("No logs found.");
}

async function search() {
  state.controller?.abort();
  const controller = new AbortController();
  state.controller = controller;
  const body = buildBody();
  const logs = $("logs");
  logs.setAttribute("aria-busy", "true");
  $("empty-notice").hidden = true;
  $("error-panel").hidden = true;
  setStatus("Searching…");
  try {
    const response = await fetch("/api/logs/search", {
      method: "POST",
      headers: JSON_HEADERS,
      credentials: "same-origin",
      body: JSON.stringify(body),
      signal: controller.signal,
    });
    if (response.status === 401) {
      showSignin(flag() ? "Your session has ended. Enter the token again." : "");
      return;
    }
    showView("logs");
    if (!response.ok) return showError(await failure(response));
    render(await response.json(), body);
  } catch (err) {
    if (controller.signal.aborted) return;
    showView("logs");
    showError(NETWORK_ERROR);
  } finally {
    if (state.controller === controller) logs.setAttribute("aria-busy", "false");
  }
}

$("tz-name").textContent = TZ;
$("signin-form").addEventListener("submit", signIn);
$("signout-button").addEventListener("click", signOut);
$("search-form").addEventListener("submit", (event) => {
  event.preventDefault();
  search();
});
$("retry-button").addEventListener("click", search);
search();
