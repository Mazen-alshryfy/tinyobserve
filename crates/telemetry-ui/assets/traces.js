window.routeTraces = (() => {
  "use strict";

  const CAP = 1000;
  const names = { services: new Set(), operations: new Set() };
  let built = false;
  let query = null;
  let cursor = null;
  let count = 0;
  let loading = false;
  let searched = false;
  let shown = false;
  let inTrace = false;
  let opener = null;
  let current = "";
  let controller = null;
  let pickSpan = null;
  let depth = 0;
  const BAD_ID = "This link does not hold a valid trace ID. A trace ID is 32 hexadecimal characters.";
  const NOT_FOUND = "No spans are stored for this trace ID. It may be older than the retention period, or the ID may be wrong.";
  const SLOW = "Opening the trace took too long. Try again in a moment.";

  const plural = (n) => `${n.toLocaleString("en-US")} span${n === 1 ? "" : "s"}`;
  const cap = () => Number(getComputedStyle(document.documentElement).getPropertyValue("--indent-cap"));

  function fmtDuration(value) {
    const n = BigInt(value);
    if (!n) return "0 ms";
    const secs = Number(n / 1000000000n);
    if (secs >= 3600) return `${Math.floor(secs / 3600)} h ${Math.floor((secs % 3600) / 60)} min`;
    if (secs >= 60) return `${Math.floor(secs / 60)} min ${secs % 60} s`;
    const units = [["s", 1e9], ["ms", 1e6], ["µs", 1e3], ["ns", 1]];
    let at = units.findIndex(([, size]) => n >= BigInt(size));
    const show = () => Number((Number(n) / units[at][1]).toPrecision(3));
    if (at < 0) at = 3;
    if (show() >= 1000 && at > 0) at--;
    return `${show()} ${units[at][0]}`;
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
    $("attributes-hint").textContent =
      "One key=value per line, matched on one span. Put a value in quotes to match it as text. Quote a key that contains =, for example \"flag=checkout.v2\"=on.";
    form.append(
      $("range-field"),
      service,
      textField("operation", "Operation", "field-op", "Exact span name, for example GET /cart.", "trace-operations"),
      duration,
      errors,
      $("custom-range"),
      $("more-filters"),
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
    const results = Object.assign(el("div", "results"), { id: "traces-results" });
    results.append(notice, panel, list, more);

    const view = Object.assign(el("div", "trace-view"), { id: "trace-view", hidden: true });
    const status = Object.assign(el("p", "status"), { id: "trace-status", tabIndex: -1 });
    status.setAttribute("role", "status");
    const failed = Object.assign(el("div", "error-panel"), { id: "trace-error", hidden: true });
    failed.setAttribute("role", "alert");
    failed.append(
      Object.assign(el("h2", "", "Can't open the trace"), { id: "trace-error-heading", tabIndex: -1 }),
      Object.assign(el("p"), { id: "trace-error-text" }),
      button("trace-retry", "Try again"),
    );
    view.append(
      button("trace-back", "Back to results"),
      Object.assign(el("h2"), { id: "trace-title", tabIndex: -1 }),
      Object.assign(el("div", "trace-head"), { id: "trace-head" }),
      status,
      failed,
      Object.assign(el("div", "trace-body"), { id: "trace-body" }),
    );
    $("traces-status").before(form);
    $("traces-status").after(results, view);

    $("trace-back").addEventListener("click", back);
    $("trace-retry").addEventListener("click", () => open(current));
    list.addEventListener("click", (event) => {
      opener = event.target.closest("a") || opener;
    });
    window.addEventListener("hashchange", route);

    form.addEventListener("submit", (event) => {
      event.preventDefault();
      run();
    });
    $("traces-retry").addEventListener("click", () => run());
    $("traces-load").addEventListener("click", () => run(true));
    $("traces-more-retry").addEventListener("click", () => run(true));
    window.matchMedia("(min-width: 48rem)").addEventListener("change", () => {
      for (const time of list.querySelectorAll("time")) time.textContent = rowTime(new Date(time.dateTime));
      for (const label of $("trace-body").querySelectorAll(".lvl")) label.hidden = Number(label.dataset.depth) <= cap();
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
    const { start, end, attrs } = readCommon(bad);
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
    if (Object.keys(attrs).length) body.attributes = attrs;
    if ($("errors-only").checked) body.errors_only = true;
    return body;
  }

  function urlParams() {
    const params = rangeParams($("range").value, $("from").value, $("to").value);
    for (const [key, id] of [["service", "service"], ["operation", "operation"], ["min_ms", "min-ms"]]) {
      const value = $(id).value.trim();
      if (value) params.set(key, value);
    }
    for (const line of attrLines()) addAttr(params, line);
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
    const link = Object.assign(el("a"), { href: "#trace=" + trace.trace_id });
    link.append(time, status, service, name, el("span", "dur", fmtDuration(trace.duration_nanos)), el("span", "spans", plural(trace.span_count)));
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
      if (!response.ok) {
        const sentence = await failure(response);
        if (!controller.signal.aborted) fail(sentence, more);
        return;
      }
      const data = await response.json();
      if (!more) {
        query = body;
        state.last = [millis(body.start_unix_nano), millis(body.end_unix_nano)];
        searched = true;
        history.replaceState(null, "", "?" + params + location.hash);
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

  function buildTree(spans) {
    const nodes = spans.map((span, i) => ({
      span,
      i,
      start: BigInt(span.start_time_unix_nano),
      depth: 0,
      parent: null,
      children: [],
      orphan: false,
    }));
    const byId = new Map();
    for (const n of nodes) if (!byId.has(n.span.span_id)) byId.set(n.span.span_id, n);
    const order = (a, b) => (a.start < b.start ? -1 : a.start > b.start ? 1 : a.i - b.i);
    const pending = new Map(nodes.map((n) => [n, []]));
    const tops = [];
    for (const n of nodes) {
      const id = n.span.parent_span_id;
      const root = /^0*$/.test(id);
      const parent = root ? null : byId.get(id);
      if (parent) pending.get(parent).push(n);
      else {
        n.orphan = !root;
        tops.push(n);
      }
    }
    const rows = [];
    const seen = new Set();
    const visit = (top) => {
      const stack = [top];
      while (stack.length) {
        const n = stack.pop();
        if (seen.has(n)) continue;
        seen.add(n);
        rows.push(n);
        const kids = pending.get(n).filter((c) => !seen.has(c)).sort(order);
        kids.forEach((c, k) => Object.assign(c, { parent: n, depth: n.depth + 1, pos: k + 1, size: kids.length }));
        n.children = kids;
        for (let k = kids.length - 1; k >= 0; k--) stack.push(kids[k]);
      }
    };
    tops.sort(order).forEach(visit);
    for (const n of nodes.slice().sort(order)) {
      if (seen.has(n)) continue;
      n.orphan = true;
      tops.push(n);
      visit(n);
    }
    tops.forEach((n, k) => Object.assign(n, { pos: k + 1, size: tops.length }));
    return { rows, tops };
  }

  function visible(nodes) {
    const out = [];
    const stack = nodes.slice().reverse();
    while (stack.length) {
      const n = stack.pop();
      out.push(n);
      if (n.open) for (let k = n.children.length - 1; k >= 0; k--) stack.push(n.children[k]);
    }
    return out;
  }

  function drawTree({ rows, tops }, t0, total, panel) {
    const tree = el("ul");
    tree.setAttribute("role", "tree");
    tree.setAttribute("aria-labelledby", "trace-title");
    const expand = Object.assign(el("button", "button", "Expand all"), { type: "button" });
    const sync = () => {
      expand.hidden = !rows.some((n) => n.children.length && !n.open);
    };
    const fraction = (value) => (total ? Number((value * 1000000n) / total) / 1e6 : 0);
    const service = (n) => n.span.resource_attributes?.["service.name"];

    const after = (nanos, from) => {
      const gap = BigInt(nanos) - from;
      return gap > 0n ? gap : 0n;
    };
    const makeRow = (n) => {
      const s = n.span;
      const begin = n.start - t0;
      const span = after(s.end_time_unix_nano, n.start);
      const li = el("li");
      li.node = n;
      li.style.setProperty("--depth", n.depth);
      for (const [key, value] of [["role", "treeitem"], ["aria-level", n.depth + 1], ["aria-setsize", n.size], ["aria-posinset", n.pos], ["aria-selected", "false"], ["tabindex", -1]]) {
        li.setAttribute(key, value);
      }
      if (n.children.length) li.setAttribute("aria-expanded", Boolean(n.open));
      const twisty = el("span", "twisty");
      twisty.setAttribute("aria-hidden", "true");
      const line = el("div", "line");
      line.append(twisty);
      const label = Object.assign(el("span", "lvl", "L" + (n.depth + 1)), { hidden: n.depth <= cap() });
      label.dataset.depth = n.depth;
      label.setAttribute("aria-hidden", "true");
      line.append(label);
      if (s.status_code === 2) line.append(el("span", "sev sev-error", "ERROR"));
      if (n.orphan) line.append(el("span", "orph", "(parent missing)"));
      const name = el("span", "sname");
      name.append(el("span", "sn", s.name));
      const svc = service(n);
      const shown = svc !== undefined && (!n.parent || svc !== service(n.parent)) ? String(svc) : "";
      if (shown) name.append(" ", el("span", "rsvc", shown));
      const dur = fmtDuration(span);
      line.append(name, el("span", "dur", dur));
      const parts = [s.status_code === 2 && "ERROR", n.orphan && "(parent missing)", s.name, shown, dur];
      li.setAttribute("aria-label", `${parts.filter(Boolean).join(" ")}, starts at ${fmtDuration(begin)}`);
      const bar = el("div", s.status_code === 2 ? "wbar wbar-error" : "wbar");
      const start = fraction(begin);
      bar.style.setProperty("--start", start);
      bar.style.setProperty("--width", Math.min(fraction(span), 1 - start));
      const track = el("div", "track");
      track.setAttribute("aria-hidden", "true");
      track.append(bar);
      li.append(line, track);
      return li;
    };
    const rowOf = (n) => (n.li ??= makeRow(n));

    const toggle = (n) => {
      if (n.open) {
        const gone = visible(n.children);
        n.open = false;
        for (const d of gone) d.li.remove();
      } else {
        n.open = true;
        n.li.after(...visible(n.children).map(rowOf));
      }
      n.li.setAttribute("aria-expanded", n.open);
      sync();
    };
    const g = (title, pairs, tag = "h3") => {
      const box = group(title, pairs);
      box.firstChild.replaceWith(el(tag, "", title));
      return box;
    };
    const list = (title, items, make) => {
      const box = el("div");
      box.append(el("h3", "", `${title} (${items.length})`));
      const ol = el("ol");
      ol.append(...items.map(make));
      box.append(items.length ? ol : el("p", "muted", "None"));
      return box;
    };
    const attrs = (object) => (entries(object).length ? g("Attributes", entries(object), "h4") : "");
    const showDetail = (n) => {
      const s = n.span;
      const at = (nanos) => {
        const date = new Date(millis(nanos));
        return `${day(date)} ${clock(date)} (${utc(nanos)})`;
      };
      const svc = service(n);
      const status = ["Unset", "OK", "Error"][s.status_code] ?? s.status_code;
      const pairs = [
        ["Service", svc === undefined ? "(no service)" : svc],
        ["Status", status + (s.status_message ? ": " + s.status_message : "")],
        ["Kind", ["Unspecified", "Internal", "Server", "Client", "Producer", "Consumer"][s.kind] ?? s.kind],
        ["Start", at(s.start_time_unix_nano)],
        ["Offset", `${fmtDuration(n.start - t0)} after the trace start`],
        ["Duration", fmtDuration(after(s.end_time_unix_nano, n.start))],
        ["Span ID", s.span_id],
        ["Parent span ID", /^0*$/.test(s.parent_span_id) ? "None" : s.parent_span_id + (n.orphan ? " (not stored)" : "")],
      ];
      if (s.trace_state) pairs.push(["Trace state", s.trace_state]);
      if (s.flags) pairs.push(["Flags", s.flags]);
      if (s.scope_name || s.scope_version) pairs.push(["Scope", `${s.scope_name} ${s.scope_version}`.trim()]);
      const back = Object.assign(el("button", "button", "Back to the waterfall"), { type: "button" });
      back.addEventListener("click", () => sel.li.focus());
      panel.replaceChildren(
        Object.assign(el("h3", "", s.name), { id: "span-title", tabIndex: -1 }),
        back,
        g("Span", pairs),
        g("Span attributes", entries(s.attributes)),
        g("Resource attributes", entries(s.resource_attributes)),
        list("Events", s.events, (event) => {
          const li = el("li");
          li.append(el("span", "mono", `+${fmtDuration(after(event.time_unix_nano, n.start))} ${event.name}`), attrs(event.attributes));
          return li;
        }),
        list("Links", s.links, (link) => {
          const li = el("li");
          const to = Object.assign(el("a", "", link.trace_id), { href: `#trace=${link.trace_id}&span=${link.span_id}` });
          li.append("Trace ID ", to, `, span ${link.span_id}${link.trace_state ? `, state ${link.trace_state}` : ""}`, attrs(link.attributes));
          return li;
        }),
      );
    };

    let sel = null;
    const select = (n, write) => {
      const chain = [];
      for (let p = n.parent; p; p = p.parent) chain.unshift(p);
      for (const p of chain) if (!p.open) toggle(p);
      if (sel) {
        sel.li.setAttribute("aria-selected", "false");
        sel.li.tabIndex = -1;
      }
      sel = n;
      const li = rowOf(n);
      li.setAttribute("aria-selected", "true");
      li.tabIndex = 0;
      showDetail(n);
      if (write) history.replaceState(history.state, "", `#trace=${current}&span=${n.span.span_id}`);
      li.scrollIntoView({ block: "nearest" });
    };
    tree.addEventListener("click", (event) => {
      const n = event.target.closest("li")?.node;
      if (!n) return;
      if (event.target.closest(".twisty") && n.children.length) {
        const closing = n.open;
        toggle(n);
        for (let p = sel; closing && p; p = p.parent) if (p === n) return select(n, true);
      } else {
        select(n, true);
        if (!window.matchMedia("(min-width: 48rem)").matches) $("span-title").focus();
      }
    });
    tree.addEventListener("keydown", (event) => {
      const n = event.target.node;
      if (!n) return;
      const shown = visible(tops);
      const at = shown.indexOf(n);
      let to = null;
      if (event.key === "ArrowDown") to = shown[at + 1];
      else if (event.key === "ArrowUp") to = shown[at - 1];
      else if (event.key === "Home") to = shown[0];
      else if (event.key === "End") to = shown[shown.length - 1];
      else if (event.key === "ArrowRight" && n.children.length) {
        if (n.open) to = n.children[0];
        else toggle(n);
      } else if (event.key === "ArrowLeft") {
        if (n.open) toggle(n);
        else to = n.parent;
      } else if (event.key === "Enter" || event.key === " ") $("span-title").focus();
      else return;
      event.preventDefault();
      if (to) {
        select(to, true);
        to.li.focus();
      }
    });
    expand.addEventListener("click", () => {
      for (const n of rows) {
        if (!n.children.length) continue;
        n.open = true;
        n.li?.setAttribute("aria-expanded", "true");
      }
      tree.replaceChildren(...visible(tops).map(rowOf));
      sync();
      const status = $("trace-status");
      status.textContent = status.textContent.replace("Levels 3 and deeper are collapsed. ", "");
      sel.li.focus();
    });

    const deep = rows.length > 500;
    for (const n of rows) n.open = n.children.length > 0 && (!deep || n.depth < 1);
    tree.append(...visible(tops).map(rowOf));
    sync();
    const first = tops.find((n) => !n.orphan) || rows[0];
    const pick = (id, write) => {
      const hit = id && rows.find((n) => n.span.span_id === id);
      select(hit || (!id && sel) || first, write);
      return hit;
    };
    return { tree, expand, deep, pick };
  }

  function drawAxis(total) {
    const axis = el("div", "axis");
    axis.setAttribute("aria-hidden", "true");
    for (let k = 0; k <= (total ? 4 : 0); k++) {
      const tick = el("span", "tick", fmtDuration((total * BigInt(k)) / 4n));
      tick.style.setProperty("--at", k / 4);
      axis.append(tick);
    }
    return axis;
  }

  function notice(heading, text) {
    const box = el("div", "notice");
    box.append(el("h2", "", heading), el("p", "", text));
    return box;
  }

  function draw(data) {
    const spans = data.spans;
    if (!spans.length) return traceFail(NOT_FOUND, false);
    let t0 = null;
    let end = 0n;
    for (const s of spans) {
      const [from, to] = [BigInt(s.start_time_unix_nano), BigInt(s.end_time_unix_nano)];
      if (t0 === null || from < t0) t0 = from;
      if (to > end) end = to;
    }
    t0 ??= 0n;
    const total = end > t0 ? end - t0 : 0n;
    const root = data.root;
    const panel = el("section", "detail");
    panel.setAttribute("aria-labelledby", "span-title");
    const built = buildTree(spans);
    const tree = drawTree(built, t0, total, panel);
    const title = root ? root.name : "Trace without a root span";
    document.title = `Trace ${root ? root.name : data.trace_id.slice(0, 8)} · tinyobserve`;
    $("trace-title").textContent = title;

    const meta = el("p", "meta");
    if (data.error) meta.append(el("span", "sev sev-error", "ERROR"));
    const date = new Date(millis(data.start_unix_nano));
    meta.append(
      el("span", root?.service ? "" : "muted", root?.service || "(no service)"),
      el("span", "", rowTime(date)),
      el("span", "", fmtDuration(data.duration_nanos)),
      el("span", "", plural(data.span_count)),
    );
    const id = el("p", "trace-id");
    id.append(el("span", "", "Trace ID "), el("span", "", data.trace_id));
    const head = $("trace-head");
    head.replaceChildren(meta, id);
    const returned = spans.length.toLocaleString("en-US");
    if (data.truncated) {
      head.append(
        notice(
          "This trace is too large to show whole",
          `Showing the first ${returned} of ${data.span_count.toLocaleString("en-US")} spans, earliest first. Spans after that are left out.`,
        ),
      );
    }
    if (data.incomplete && (!data.truncated || !root || built.rows.some((n) => n.orphan))) {
      head.append(
        notice(
          "Part of this trace is missing",
          'Some spans of this trace are not stored, often because retention deleted an older day. Spans whose parent is missing are shown at the top level and marked "(parent missing)".',
        ),
      );
    }
    const note = data.truncated
      ? `Showing ${returned} of ${data.span_count.toLocaleString("en-US")} spans.`
      : plural(data.span_count) + ".";
    const waterfall = el("div", "waterfall");
    waterfall.append(tree.expand, drawAxis(total), tree.tree);
    $("trace-body").replaceChildren(waterfall, panel);
    const want = new URLSearchParams(location.hash.slice(1)).get("span")?.toLowerCase();
    const hit = tree.pick(want, false);
    pickSpan = tree.pick;
    $("trace-status").textContent =
      `${note} ${tree.deep ? "Levels 3 and deeper are collapsed. " : ""}Times are in ${TZ}.` +
      (want && !hit ? " The linked span is not in this trace." : "");
    (hit ? hit.li : $("trace-title")).focus();
  }

  async function traceFailure(response) {
    const message = await errorMessage(response);
    if (response.status === 404) return NOT_FOUND;
    if (response.status === 503 && ["query timed out", "storage read timed out"].includes(message)) return SLOW;
    if (response.status === 503 && BUSY_SENTENCES[message]) return BUSY_SENTENCES[message];
    if (response.status === 400) return `The server refused the request: ${message}.`;
    return "The server could not open the trace. Check the tinyobserve logs, then try again.";
  }

  function traceFail(sentence, retry) {
    $("trace-title").textContent = "Trace";
    document.title = (sentence === NOT_FOUND ? "Trace not found" : "Traces") + " · tinyobserve";
    $("trace-head").replaceChildren();
    $("trace-body").replaceChildren();
    $("trace-error-text").textContent = sentence;
    $("trace-retry").hidden = !retry;
    $("trace-error").hidden = false;
    $("trace-status").textContent = "The trace did not load.";
    $("trace-error-heading").focus();
  }

  function showView(trace) {
    for (const id of ["traces-form", "traces-status", "traces-results"]) $(id).hidden = trace;
    $("trace-view").hidden = !trace;
    if (!trace) {
      document.title = "Traces · tinyobserve";
      if (inTrace) (opener?.isConnected ? opener : $("traces-title")).focus();
      shown = true;
    }
    inTrace = trace;
  }

  async function open(id) {
    controller?.abort();
    showView(true);
    current = id;
    pickSpan = null;
    $("trace-error").hidden = true;
    $("trace-title").textContent = "Loading trace";
    $("trace-head").replaceChildren();
    $("trace-body").replaceChildren();
    document.title = "Traces · tinyobserve";
    if (!/^[0-9a-f]{32}$/.test(id)) return traceFail(BAD_ID, false);
    $("trace-status").textContent = "Loading trace…";
    const mine = (controller = new AbortController());
    try {
      const response = await post("/api/traces/get", { trace_id: id }, mine.signal);
      if (response.status === 401) {
        showSignin(flag() ? SESSION_ENDED : "");
        return;
      }
      if (!response.ok) {
        const sentence = await traceFailure(response);
        if (!mine.signal.aborted) traceFail(sentence, response.status !== 404);
        return;
      }
      draw(await response.json());
    } catch (err) {
      if (!mine.signal.aborted) traceFail(NETWORK_ERROR, true);
    }
  }

  function back() {
    if (shown) {
      history.go(-depth);
    } else {
      history.pushState(null, "", location.pathname + location.search);
      route();
    }
  }

  function route() {
    const params = new URLSearchParams(location.hash.slice(1));
    const id = params.get("trace")?.toLowerCase();
    if (id !== undefined) {
      depth = history.state?.d ?? depth + 1;
      history.replaceState({ d: depth }, "");
      if (id === current && pickSpan) pickSpan(params.get("span")?.toLowerCase(), false)?.li.focus();
      else open(id);
      return;
    }
    controller?.abort();
    pickSpan = null;
    depth = 0;
    showView(false);
    if (!searched) run();
  }

  const start = () => {
    if (!built) {
      built = true;
      build();
      readQuery();
    }
    route();
  };
  start.reset = () => {
    controller?.abort();
    [pickSpan, query, cursor, current, searched, count, loading] = [null, null, null, "", false, 0, false];
    names.services.clear();
    names.operations.clear();
    if (!built) return;
    for (const id of ["traces-list", "trace-head", "trace-body"]) $(id).replaceChildren();
    for (const id of ["traces-empty", "traces-error", "traces-more", "trace-error"]) $(id).hidden = true;
  };
  return start;
})();
