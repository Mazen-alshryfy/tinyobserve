window.routeTraces = (() => {
  "use strict";

  const CAP = 1000;
  const names = { services: new Set(), operations: new Set() };
  let built = false;
  let query = null;
  let cursor = null;
  let count = 0;
  let loading = false;

  function fmtDuration(value) {
    const n = BigInt(value);
    const secs = Number(n / 1000000000n);
    if (secs >= 3600) return `${Math.floor(secs / 3600)} h ${Math.floor((secs % 3600) / 60)} min`;
    if (secs >= 60) return `${Math.floor(secs / 60)} min ${secs % 60} s`;
    const [unit, size] = [["s", 1e9], ["ms", 1e6], ["µs", 1e3]].find(([, size]) => n >= BigInt(size)) || ["ns", 1];
    return `${Number((Number(n) / size).toPrecision(3))} ${unit}`;
  }

  function minMs(text) {
    const trimmed = text.trim();
    const number = trimmed === "" ? 0 : Number(trimmed);
    return number >= 0 && Number.isFinite(number) ? number : null;
  }

  function textField(id, label, className, hint, list) {
    const box = el("div", "field " + className);
    const input = Object.assign(el("input"), { id, type: "text", autocomplete: "off", spellcheck: false });
    input.setAttribute("aria-describedby", id + "-hint");
    const note = el("p", "hint", hint);
    note.id = id + "-hint";
    box.append(Object.assign(el("label", "", label), { htmlFor: id }), input, note);
    if (list) {
      input.setAttribute("list", list);
      box.append(Object.assign(el("datalist"), { id: list }));
    }
    return box;
  }

  function build() {
    const form = Object.assign(el("form", "filters"), { id: "traces-form", noValidate: true });
    const service = $("service").closest(".field");
    $("service").setAttribute("list", "trace-services");
    $("service-hint").textContent = "Exact service.name of a span. Leave empty for all services.";
    service.append(Object.assign(el("datalist"), { id: "trace-services" }));

    const duration = textField("min-ms", "Min. duration (ms)", "field-dur", "Matches a span at least this long, not the whole trace.");
    duration.querySelector("input").inputMode = "decimal";
    duration.append(Object.assign(el("p", "field-error"), { id: "min-ms-error", hidden: true }));

    const check = el("label", "check");
    check.append(Object.assign(el("input"), { id: "errors-only", type: "checkbox" }), "Only traces with errors");
    const errors = el("div", "field field-check");
    errors.append(check);

    const search = Object.assign(el("button", "button-primary", "Search"), { id: "traces-search", type: "submit" });
    form.append(
      $("range-field"),
      service,
      textField("operation", "Operation", "field-op", "Exact span name, for example GET /cart.", "trace-operations"),
      duration,
      errors,
      $("custom-range"),
      search,
    );

    const notice = Object.assign(el("div", "notice"), { id: "traces-empty", hidden: true });
    notice.append(el("h2", "", "No traces found"), Object.assign(el("p"), { id: "traces-empty-text" }));
    const button = (id, label) => Object.assign(el("button", "button", label), { id, type: "button" });
    const panel = Object.assign(el("div", "error-panel"), { id: "traces-error", hidden: true });
    panel.setAttribute("role", "alert");
    panel.append(
      Object.assign(el("h2", "", "The search did not work"), { id: "traces-error-heading", tabIndex: -1 }),
      Object.assign(el("p"), { id: "traces-error-text" }),
      button("traces-retry", "Try again"),
    );
    const list = Object.assign(el("ol", "traces"), { id: "traces-list" });
    list.setAttribute("aria-label", "Traces, newest first");
    const more = Object.assign(el("div", "more"), { id: "traces-more", hidden: true });
    const moreError = Object.assign(el("div", "error-panel"), { id: "traces-more-error", hidden: true });
    moreError.setAttribute("role", "alert");
    moreError.append(
      el("h2", "", "The search did not work"),
      Object.assign(el("p"), { id: "traces-more-error-text" }),
      button("traces-more-retry", "Try again"),
    );
    more.append(
      button("traces-load", "Load older traces"),
      Object.assign(el("p", "end-note"), { id: "traces-end", tabIndex: -1, hidden: true }),
      moreError,
    );
    $("traces-status").before(form);
    $("traces-status").after(notice, panel, list, more);

    form.addEventListener("submit", (event) => {
      event.preventDefault();
      run();
    });
    $("traces-retry").addEventListener("click", () => run());
    $("traces-load").addEventListener("click", () => run(true));
    $("traces-more-retry").addEventListener("click", () => run(true));
    window.matchMedia("(min-width: 48rem)").addEventListener("change", () => {
      for (const time of list.querySelectorAll("time")) time.textContent = rowTime(new Date(time.dateTime));
    });
  }

  function readQuery() {
    const params = new URLSearchParams(location.search);
    $("operation").value = params.get("operation")?.trim() || "";
    const ms = params.get("min_ms") || "";
    $("min-ms").value = minMs(ms) === null ? "" : ms;
    $("errors-only").checked = params.get("errors") === "1";
  }

  function readBody() {
    const invalid = [];
    const bad = checker(invalid);
    const { start, end } = readCommon(bad);
    fieldError($("min-ms"), $("min-ms-error"), "");
    const ms = minMs($("min-ms").value);
    if (ms === null) bad("min-ms", "Error: Enter a duration in milliseconds, 0 or more.");
    if (invalid.length) {
      invalid[0].focus();
      return null;
    }
    const body = { start_unix_nano: nanos(start), end_unix_nano: nanos(end), limit: 50 };
    const service = $("service").value.trim();
    const operation = $("operation").value.trim();
    if (service) body.service = service;
    if (operation) body.operation = operation;
    if (ms) body.min_duration_nanos = String(Math.round(ms * 1e6));
    if ($("errors-only").checked) body.errors_only = true;
    return body;
  }

  function urlParams() {
    const params = rangeParams($("range").value, $("from").value, $("to").value);
    for (const [key, id] of [["service", "service"], ["operation", "operation"], ["min_ms", "min-ms"]]) {
      const value = $(id).value.trim();
      if (value) params.set(key, value);
    }
    if ($("errors-only").checked) params.set("errors", "1");
    return params;
  }

  function item(trace) {
    const date = new Date(millis(trace.start_unix_nano));
    const root = trace.root;
    if (root?.service) names.services.add(root.service);
    if (root) names.operations.add(root.name);
    const time = Object.assign(el("time", "", rowTime(date)), { dateTime: date.toISOString() });
    const status = trace.error ? el("span", "sev sev-error", "ERROR") : el("span", "sev");
    const service = root?.service ? el("span", "svc", root.service) : el("span", "svc muted", "(no service)");
    const name = root
      ? el("span", "tname", root.name + (trace.incomplete ? " (incomplete)" : ""))
      : el("span", "tname muted", "(root span missing)");
    const spans = `${trace.span_count} span${trace.span_count === 1 ? "" : "s"}`;
    const link = Object.assign(el("a"), { href: "#trace=" + trace.trace_id });
    link.append(time, status, service, name, el("span", "dur", fmtDuration(trace.duration_nanos)), el("span", "spans", spans));
    const li = el("li");
    li.append(link);
    return li;
  }

  function suggest(id, set) {
    $(id).replaceChildren(...[...set].sort().map((value) => Object.assign(el("option"), { value })));
  }

  function render(data, body, more) {
    const rows = data.traces.map(item);
    if (more) $("traces-list").append(...rows);
    else $("traces-list").replaceChildren(...rows);
    count = (more ? count : 0) + rows.length;
    cursor = data.next_cursor;
    suggest("trace-services", names.services);
    suggest("trace-operations", names.operations);

    const capped = count >= CAP;
    const hasMore = cursor !== null && !capped;
    const hadFocus = document.activeElement === $("traces-load");
    $("traces-more").hidden = !count && cursor === null;
    $("traces-load").hidden = !hasMore;
    $("traces-load").textContent = "Load older traces";
    $("traces-more-error").hidden = true;
    $("traces-end").hidden = hasMore;
    $("traces-end").textContent =
      capped && cursor !== null
        ? "1,000 traces loaded. Narrow the time range or filters to see older ones."
        : "No older traces in this range.";
    if (hadFocus && !hasMore) $("traces-end").focus();

    if (!rows.length && cursor !== null) {
      setStatus("No more matches in this stretch. Older traces may still match.");
    } else if (count) {
      setStatus(`Showing ${count} ${count === 1 ? "trace" : "traces"}, newest first. Times are in ${TZ}.`);
    } else {
      const range = between(body.start_unix_nano, body.end_unix_nano);
      $("traces-empty-text").textContent = `Nothing matches these filters between ${range}. Try a wider time range or remove a filter.`;
      $("traces-empty").hidden = false;
      setStatus("No traces found.");
    }
  }

  function fail(sentence, more) {
    if (more) {
      $("traces-more-error-text").textContent = sentence;
      $("traces-load").hidden = $("traces-end").hidden = true;
      $("traces-more-error").hidden = false;
      $("traces-more-retry").focus();
      return;
    }
    $("traces-list").replaceChildren();
    count = 0;
    cursor = null;
    $("traces-more").hidden = true;
    $("traces-error-text").textContent = sentence;
    $("traces-error").hidden = false;
    setStatus("The search did not work.");
    $("traces-error-heading").focus();
  }

  async function run(more = false) {
    const body = more ? { ...query, cursor } : readBody();
    if (!body || (more && (loading || cursor === null))) return;
    const params = more ? null : urlParams();
    state.controller?.abort();
    const controller = new AbortController();
    state.controller = controller;
    loading = true;
    if (more) {
      $("traces-more-error").hidden = true;
      $("traces-load").hidden = false;
      $("traces-end").hidden = true;
      $("traces-load").textContent = "Loading…";
    } else {
      $("traces-list").setAttribute("aria-busy", "true");
      $("traces-empty").hidden = $("traces-error").hidden = true;
      setStatus("Searching…");
    }
    try {
      const response = await post("/api/traces/search", body, controller.signal);
      if (response.status === 401) {
        showSignin(flag() ? SESSION_ENDED : "");
        return;
      }
      if (!response.ok) return fail(await failure(response), more);
      const data = await response.json();
      if (!more) {
        query = body;
        state.last = [millis(body.start_unix_nano), millis(body.end_unix_nano)];
        history.replaceState(null, "", "?" + params);
        updateNav();
      }
      render(data, body, more);
    } catch (err) {
      if (!controller.signal.aborted) fail(NETWORK_ERROR, more);
    } finally {
      if (state.controller === controller) {
        loading = false;
        $("traces-list").setAttribute("aria-busy", "false");
      }
    }
  }

  return () => {
    if (!built) {
      built = true;
      build();
      readQuery();
    }
    run();
  };
})();
