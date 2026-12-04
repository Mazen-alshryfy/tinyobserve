window.routeMetrics = (() => {
  "use strict";

  const BY_KIND = {
    gauge: ["avg", "min", "max", "last", "sum"],
    counter: ["rate", "last"],
    updowncounter: ["last", "avg", "min", "max", "sum", "rate"],
    histogram: ["p95", "p50", "p99", "quantile"],
    summary: ["p95", "p50", "p99", "quantile", "avg", "rate"],
  };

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

  const STEP_HINT = "Use a step at least as long as the collection interval, often 1 minute.";
  const AGG_ERROR = "Error: This metric can't use this aggregation (server said: {}). Pick another one.";
  const FIELD_ERRORS = [
    ["needs a sum metric", "agg", AGG_ERROR],
    ["need a histogram metric", "agg", AGG_ERROR],
    ["support only quantiles", "agg", AGG_ERROR],
    ["quantile, it has", "agg", AGG_ERROR],
    ["mixes summaries", "agg", AGG_ERROR],
    ["too many steps", "step", "Error: Too many points. Pick a larger step."],
    ["too many groups", "by", "Error: More than 100 groups. Remove a key or add an attribute filter."],
  ];

  const FIELDS = ["name", "agg", "quantile", "step", "by"];
  const snapshot = () => [...FIELDS, "attributes", "range", ...($("range").value === "custom" ? ["from", "to"] : [])].map((id) => $(id).value).join("\n");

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
    const on = select.value === "quantile";
    $("quantile").closest(".field").hidden = !on;
    if (!on) fieldError($("quantile"), $("quantile-error"), "");
  }

  function showNotice(heading, text = "") {
    $("notice-heading").textContent = heading;
    $("notice-text").textContent = text;
    $("metrics-notice").hidden = !heading;
  }

  const counts = new Map();
  const list = $("metric-list");
  const summary = $("metric-list-summary");
  const listHint = $("metric-list-hint");
  const table = $("metric-table");

  function renderMetricList() {
    const bySeries = $("metric-sort").value === "series";
    const [metric, series] = table.tHead.rows[0].cells;
    metric.ariaSort = bySeries ? null : "ascending";
    series.ariaSort = bySeries ? "descending" : null;
    const params = rangeParams($("range").value, $("from").value, $("to").value);
    const body = table.tBodies[0];
    body.replaceChildren();
    const byName = (a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0);
    for (const [name, count] of [...counts].sort((a, b) => (bySeries && b[1] - a[1]) || byName(a, b))) {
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
      : `${n.toLocaleString("en-US")} ${n === 1 ? "metric" : "metrics"} in this time range`;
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
    for (const id of FIELDS) fieldError($(id), $(id + "-error"), "");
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
    const agg = $("agg").value;
    const text = $("quantile").value;
    const q = Number(text);
    if (agg === "quantile" && (text === "" || !(q >= 0 && q <= 1))) {
      bad("quantile", "Error: Enter a quantile from 0 to 1, for example 0.75.");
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
      aggregation: agg === "quantile" ? { quantile: q } : agg,
    };
    if (Object.keys(attrs).length) body.attributes = attrs;
    if (by.length) body.by = by;
    const url = rangeParams($("range").value, $("from").value, $("to").value);
    url.set("name", name);
    url.set("agg", agg);
    if (agg === "quantile") url.set("quantile", text);
    if (manual) url.set("step", manual);
    if (by.length) url.set("by", by.join(","));
    for (const line of attrLines()) addAttr(url, line);
    state.last = [start, end];
    const label = (id) => $(id).selectedOptions[0].textContent;
    const when = $("range").value === "custom" ? null : label("range").toLowerCase();
    return { body, url, name, step, by, agg: body.aggregation, aggText: aggLabel(body.aggregation), unit: descriptor(name)?.unit ?? "", kind: descriptor(name)?.kind, when, span: [start, end] };
  }

  function showPanel(sentence) {
    clearChart();
    $("metrics-error-text").textContent = sentence;
    $("metrics-error").hidden = false;
    setStatus("The chart did not load.");
    $("metrics-error-heading").focus();
  }

  async function queryFailure(response, signal, sent) {
    if (response.status === 400) {
      const message = await errorMessage(response.clone());
      if (signal.aborted) return;
      const hit = FIELD_ERRORS.find(([needle]) => message.includes(needle));
      if (hit) {
        if (snapshot() === sent) {
          fieldError($(hit[1]), $(hit[1] + "-error"), hit[2].replace("{}", () => message));
          $(hit[1]).focus();
        }
        setStatus("The chart did not load.");
        return;
      }
    }
    const sentence = await failure(response, "query");
    if (!signal.aborted) showPanel(sentence);
  }

  let chart = null;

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
      const text = typeof value === "string" ? value : value === null || typeof value === "object" ? JSON.stringify(value) : scalarText(value);
      const cell = el("td", "", text);
      const line = `${keyText(tag.key)}=${typeof value === "string" ? `"${value}"` : text}`;
      const parsed = parseAttrs(line).attrs;
      const safe = SOURCE_TEXT || !(typeof value === "bigint" || Number.isInteger(value)) || Number.isSafeInteger(Number(value));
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
      const data = parseExact(await response.text());
      for (const t of data.tags) for (const v of t.values) exact(v, "value");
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
    const sent = snapshot();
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
      if (!response.ok) return await queryFailure(response, controller.signal, sent);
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

  function readMetricsUrl() {
    const params = new URLSearchParams(location.search);
    $("name").value = (params.get("name") || "").trim();
    $("by").value = params.get("by") || "";
    $("step").value = params.get("step");
    if ($("step").value !== params.get("step")) $("step").value = "0";
    $("quantile").value = params.get("quantile") ?? "";
    syncAgg(params.get("agg") || undefined);
  }

  async function start() {
    if (await loadNames()) {
      if ($("name").value.trim()) runQuery();
    }
  }

  $("metrics-form").addEventListener("submit", (event) => {
    event.preventDefault();
    runQuery();
  });
  $("metrics-retry").addEventListener("click", () => runQuery());
  $("tags-list").addEventListener("click", (event) => {
    const button = event.target.closest(".tag-value");
    if (!button) return;
    const { key, line } = button.dataset;
    const keep = $("attributes").value.split("\n").filter((row) => row.trim() && !Object.hasOwn(parseAttrs(row).attrs ?? {}, key));
    if (parseAttrs($("attributes").value).attrs?.[key] !== parseAttrs(line).attrs[key]) keep.push(line);
    $("attributes").value = keep.join("\n");
    $("more-filters").open = true;
    updateSummary();
    syncPressed();
    runQuery(false);
  });
  $("name").addEventListener("input", () => syncAgg());
  $("agg").addEventListener("change", () => syncAgg());
  $("metrics-form").addEventListener("input", ({ target: { id } }) => {
    const own = id === "name" || id === "quantile" ? "agg" : id;
    if (FIELDS.includes(own)) fieldError($(own), $(own + "-error"), "");
  });
  $("metric-sort").addEventListener("change", renderMetricList);
  for (const id of ["range", "from", "to"]) $(id).addEventListener("change", () => {
    updateAuto();
    loadNames();
  });
  readMetricsUrl();
  updateAuto();
  return start;
})();
