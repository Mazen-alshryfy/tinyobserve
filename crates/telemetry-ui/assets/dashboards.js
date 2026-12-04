window.routeDashboards = (() => {
  "use strict";

  const PARALLEL = 2;
  const LOG_LIMIT = 20;
  const UNITS_WAIT_MS = 1500;
  let built = false;
  let controller = null;
  let dashboards = null;
  let body = null;
  let opened = null;
  let cards = [];
  let current = null;

  const plural = (n, word) => `${n} ${word}${n === 1 ? "" : "s"}`;
  const libs = () => Promise.all([load("/uplot.js", LIB_ERROR), load("/charts.js", LIB_ERROR)]);
  const TEXT = {
    timeseries: ["Loading chart…", "No data", "Can't load this chart"],
    value: ["Loading value…", "No data", "Can't load this value"],
    logs: ["Loading logs…", "No logs found", "Can't load these logs"],
  };
  function heading(panel) {
    if (panel.title) return panel.title;
    if (panel.kind === "logs") return panel.query.service ? `Logs from ${panel.query.service}` : "Logs";
    return `${panel.query.metric}, ${aggLabel(panel.query.aggregation)}`;
  }

  function build() {
    const notice = Object.assign(el("div", "notice"), { hidden: true });
    notice.append(el("h2"), el("p"));
    const panel = Object.assign(el("div", "error-panel"), { hidden: true });
    panel.setAttribute("role", "alert");
    const retry = Object.assign(el("button", "button", "Try again"), { type: "button" });
    retry.addEventListener("click", definitions);
    panel.append(Object.assign(el("h2", "", "Can't load the dashboards"), { tabIndex: -1 }), el("p"), retry);
    const back = Object.assign(el("a", "dashboard-back", "All dashboards"), { href: "/dashboards", hidden: true });
    const update = Object.assign(el("button", "button dashboard-update", "Update charts"), { type: "submit" });
    const form = Object.assign(el("form", "filters"), { noValidate: true, hidden: true });
    form.append($("range-field"), $("custom-range"), update);
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      if (opened) reload();
    });
    const grid = Object.assign(el("div", "panel-grid"), { hidden: true });
    body = { notice, panel, back, form, grid, list: Object.assign(el("ul", "dashboard-list"), { hidden: true }) };
    $("dashboards-main").prepend(back);
    $("dashboards-title").after(form);
    $("range").addEventListener("change", () => {
      if (opened && $("range").value !== "custom") reload();
    });
    $("dashboards-main").append(notice, panel, body.list, grid);
  }

  function showNotice(heading, text) {
    body.notice.firstChild.textContent = heading;
    body.notice.lastChild.textContent = text;
    body.notice.hidden = false;
  }

  function applyRange(found) {
    const params = new URLSearchParams(location.search);
    const [range, from, to] = [$("range"), $("from"), $("to")];
    range.value = found.range;
    from.value = to.value = "";
    const want = params.get("range");
    if (want) {
      range.value = want;
      if (range.value !== want) range.value = found.range;
    }
    if (range.value === "custom") {
      from.value = params.get("from") || "";
      to.value = params.get("to") || "";
      if (!customOk(from.value, to.value)) {
        range.value = found.range;
        from.value = to.value = "";
      }
    }
    syncRange();
  }

  function windowOf() {
    const invalid = [];
    const { start, end } = readCommon(checker(invalid));
    if (invalid.length) {
      invalid[0].focus();
      return null;
    }
    const step = autoStep((end - start) / 1000);
    const when = $("range").value === "custom" ? null : $("range").selectedOptions[0].textContent.toLowerCase();
    return { start, end, step, from: alignStart(start, end, step * 1000), when };
  }

  async function loadUnits(win, signal) {
    try {
      const response = await post("/api/metrics/names", { start_unix_nano: nanos(win.start), end_unix_nano: nanos(win.end) }, signal);
      return response.ok ? (await response.json()).metrics : [];
    } catch (err) {
      return [];
    }
  }

  function buildCard(panel, i) {
    const title = Object.assign(el("h2", "", heading(panel)), { id: `panel-${i}-title`, tabIndex: -1 });
    const value = panel.kind === "value";
    const card = el("section", value ? `panel value-panel lines-${!!panel.query.by.length + !!panel.thresholds}` : "panel");
    card.setAttribute("aria-labelledby", title.id);
    const [loadingText, emptyText, errorText] = TEXT[panel.kind];
    const loading = el("p", "status", loadingText);
    const notice = Object.assign(el("div", "notice"), { hidden: true });
    notice.append(el("h3", "", emptyText), el("p"));
    const error = Object.assign(el("div", "error-panel"), { hidden: true });
    const retry = Object.assign(el("button", "button", "Try again"), { type: "button" });
    error.append(el("h3", "", errorText), el("p"), retry);
    const box = Object.assign(value ? el("ul", "tiles") : el("div", "panel-chart"), { hidden: true });
    if (value) box.setAttribute("role", "list");
    card.append(title, loading, notice, error, box);
    const p = { panel, card, loading, notice, error, box, chart: null, state: "loading" };
    if (panel.kind === "logs") logsCard(p, title);
    retry.addEventListener("click", () => rerun(p));
    return p;
  }

  function filtered(p) {
    const q = p.panel.query;
    const variable = opened.variable;
    if (!variable) return q;
    const value = variable.values[$("dashboard-var").selectedIndex];
    return { ...q, attributes: { ...q.attributes, [variable.attribute]: value } };
  }

  function logsCard(p, title) {
    p.card.classList.add("panel-logs");
    p.link = Object.assign(el("a", "dashboard-back panel-link", "Open in Logs"), { href: "/?" + logsParams(filtered(p)) });
    p.link.setAttribute("aria-describedby", title.id);
    const head = el("div", "panel-head");
    head.append(title, p.link);
    p.list = el("ol", "logs");
    p.list.setAttribute("aria-label", "Log lines, newest first");
    p.note = Object.assign(el("p", "muted", "Older lines may match too. Open in Logs to see them."), { hidden: true });
    p.card.prepend(head);
    p.box.replaceWith(p.list, p.note);
  }

  function logsParams(q) {
    const params = rangeParams($("range").value, $("from").value, $("to").value);
    for (const [key, value] of [["service", q.service], ["severity", q.min_severity], ["text", q.text]]) {
      if (value) params.set(key, value);
    }
    for (const [key, v] of Object.entries(q.attributes ?? {})) addAttr(params, attrLine(key, v));
    return params;
  }

  function setState(p, state) {
    p.state = state;
    p.card.setAttribute("aria-busy", state === "loading" ? "true" : "false");
    p.loading.hidden = state !== "loading" || p.settled;
    if (state === "loading") return;
    p.settled = true;
    p.notice.hidden = state !== "empty";
    p.error.hidden = state !== "failed";
    if (state !== "ok") {
      p.chart?.clear();
      p.list?.replaceChildren();
      p.box.hidden = true;
      if (p.note) p.note.hidden = true;
    }
  }

  async function sentence(response, noun = "query") {
    if (response.status === 400) return `The server refused the ${noun}: ${await errorMessage(response)}. Fix this Panel in the config file.`;
    return failure(response, noun);
  }

  function fail(p, text) {
    p.error.querySelector("p").textContent = text;
    setState(p, "failed");
  }

  async function fetchPanel(p, path, request, signal, noun) {
    const response = await post(path, request, signal);
    if (response.status === 401) {
      controller.abort();
      showSignin(flag() ? SESSION_ENDED : "");
      return "aborted";
    }
    if (!response.ok) {
      const text = await sentence(response, noun);
      if (signal.aborted) return "aborted";
      fail(p, text);
      return "failed";
    }
    return response;
  }

  async function metricData(p, win, from, stepMs, signal) {
    const q = p.panel.query;
    const request = {
      name: q.metric,
      start_unix_nano: nanos(from),
      end_unix_nano: nanos(win.end),
      step_nanos: nanos(stepMs),
      aggregation: q.aggregation,
    };
    const { attributes } = filtered(p);
    if (Object.keys(attributes).length) request.attributes = attributes;
    if (q.by.length) request.by = q.by;
    const response = await fetchPanel(p, "/api/metrics/query", request, signal, "query");
    if (typeof response === "string") return response;
    const data = await response.json();
    let timer, stop;
    const metrics = await Promise.race([win.units, new Promise((done) => {
      stop = () => done([]);
      timer = setTimeout(stop, UNITS_WAIT_MS);
      signal.addEventListener("abort", stop);
    })]);
    clearTimeout(timer);
    signal.removeEventListener("abort", stop);
    if (signal.aborted) return "aborted";
    if (!data.groups.length) {
      const range = between(nanos(win.start), nanos(win.end));
      p.notice.lastChild.textContent = `Nothing recorded for ${q.metric} between ${range}. Try a wider time range.`;
      setState(p, "empty");
      return "ok";
    }
    const hits = metrics.filter((metric) => metric.name === q.metric);
    return { data, unit: hits.length === 1 ? hits[0].unit : "", kind: hits.length === 1 ? hits[0].kind : undefined };
  }

  const LEVELS = { ok: "OK", warn: "Warning", critical: "Critical" };

  function levelOf(v, t) {
    if (!t || v === null) return "";
    const crossed = (limit) => limit !== null && (t.worse === "lower" ? v <= limit : v >= limit);
    return crossed(t.critical) ? "critical" : crossed(t.warn) ? "warn" : "ok";
  }

  const KINDS = {
    async timeseries(p, win, signal) {
      const { query: q, title } = p.panel;
      const got = await metricData(p, win, win.from, win.step * 1000, signal);
      if (typeof got === "string") return got;
      await libs();
      if (signal.aborted) return "aborted";
      const { data, unit, kind } = got;
      p.chart ??= window.makeChart(p.box);
      p.chart.show(data, {
        name: q.metric,
        title,
        unit,
        kind,
        agg: q.aggregation,
        aggText: aggLabel(q.aggregation),
        by: q.by,
        step: win.step,
        when: win.when,
        span: [win.start, win.end],
      });
      setState(p, "ok");
      return "ok";
    },
    async value(p, win, signal) {
      const { query: q } = p.panel;
      const got = await metricData(p, win, win.start, win.end - win.start, signal);
      if (typeof got === "string") return got;
      await load("/charts.js", LIB_ERROR);
      if (signal.aborted) return "aborted";
      const unit = makeChart.unitLabel(got.unit, q.aggregation, got.kind);
      const rank = (g) => ["critical", "warn", "ok", ""].indexOf(levelOf(g.values[0], p.panel.thresholds));
      got.data.groups.sort((a, b) => rank(a) - rank(b));
      const tiles = got.data.groups.map((g) => {
        const v = g.values[0];
        const level = levelOf(v, p.panel.thresholds);
        const tile = el("li", level ? `tile tile-${level}` : "tile");
        if (q.by.length) tile.append(el("span", "tile-label", makeChart.groupName(g.labels, q.metric)));
        if (level) tile.append(el("span", "tile-level", LEVELS[level]));
        const text = el("p", "tile-value");
        if (v === null) {
          text.append(el("span", "", "No data"));
        } else {
          const n = Math.round(v);
          text.append(Math.abs(v) >= 1e3 && Math.abs(n) < 1e4 ? String(n) : makeChart.fmt(v, ""));
          if (unit) text.append(" ", el("span", "", unit));
        }
        tile.append(text);
        return tile;
      });
      p.box.replaceChildren(...tiles);
      p.box.hidden = false;
      setState(p, "ok");
      return "ok";
    },
    logs,
  };

  async function logs(p, win, signal) {
    const q = p.panel.query;
    const request = { start_unix_nano: nanos(win.start), end_unix_nano: nanos(win.end), limit: LOG_LIMIT };
    if (q.service) request.service = q.service;
    if (q.min_severity) request.min_severity = q.min_severity;
    if (q.text) request.text = q.text;
    const { attributes } = filtered(p);
    if (Object.keys(attributes ?? {}).length) request.attributes = attributes;
    const response = await fetchPanel(p, "/api/logs/search", request, signal, "search");
    if (typeof response === "string") return response;
    const data = await response.json();
    if (signal.aborted) return "aborted";
    if (!data.logs.length) {
      p.notice.lastChild.textContent = `Nothing matches between ${between(nanos(win.start), nanos(win.end))}. Try a wider time range.`;
      setState(p, "empty");
      return "ok";
    }
    p.list.replaceChildren(...data.logs.map((log) => row(log)));
    for (const h of p.list.querySelectorAll(".detail h2")) h.replaceWith(el("h3", "", h.textContent));
    p.note.hidden = (data.next_cursor ?? null) === null;
    setState(p, "ok");
    return "ok";
  }

  async function runPanel(p, signal) {
    const render = KINDS[p.panel.kind];
    try {
      return await render(p, current.win, signal);
    } catch (err) {
      if (signal.aborted) return "aborted";
      fail(p, typeof err === "string" ? err : NETWORK_ERROR);
      return "failed";
    }
  }

  function summarize() {
    if (cards.some((p) => p.state === "loading")) return;
    const failed = cards.filter((p) => p.state === "failed").length;
    const { win } = current;
    const span = win.when ?? "between " + between(nanos(win.start), nanos(win.end));
    const count = (level) => document.querySelectorAll(`.tiles:not([hidden]) .tile-${level}`).length;
    const counts = [[count("critical"), "critical"], [count("warn"), "warning"]]
      .filter(([n]) => n)
      .map(([n, word]) => `${n} ${word}`)
      .join(", ");
    const tail = counts ? ` ${counts}.` : "";
    setStatus(
      failed
        ? `${cards.length - failed} of ${plural(cards.length, "panel")} loaded. ${failed} did not load.${tail}`
        : `${plural(cards.length, "panel")}, ${span}.${tail} Times are in ${TZ}.`,
    );
  }

  async function rerun(p) {
    if (p.state === "loading") return;
    setStatus("Loading 1 panel…");
    const { signal } = current;
    setState(p, "loading");
    if ((await runPanel(p, signal)) === "aborted") return;
    p.card.querySelector("h2").focus();
    summarize();
  }

  function discard() {
    for (const p of cards) p.chart?.destroy();
    cards = [];
  }

  async function runAll(signal) {
    let next = 0;
    const worker = async () => {
      while (!signal.aborted && next < cards.length) await runPanel(cards[next++], signal);
    };
    await Promise.all(Array.from({ length: PARALLEL }, worker));
    if (!signal.aborted) summarize();
  }

  function reload() {
    const win = windowOf();
    if (!win) return;
    controller?.abort();
    const mine = new AbortController();
    controller = mine;
    win.units = loadUnits(win, mine.signal);
    current = { win, signal: mine.signal };
    const url = new URLSearchParams({ name: opened.name });
    for (const [key, value] of rangeParams($("range").value, $("from").value, $("to").value)) url.set(key, value);
    if (opened.variable) url.set("var", String(opened.variable.values[$("dashboard-var").selectedIndex]));
    history.replaceState(null, "", "?" + url);
    updateNav();
    for (const p of cards) if (p.link) p.link.href = "/?" + logsParams(filtered(p));
    for (const p of cards) setState(p, "loading");
    setStatus(`Loading ${plural(cards.length, "panel")}…`);
    runAll(mine.signal);
  }

  function variableField({ attribute, values }) {
    const want = new URLSearchParams(location.search).get("var");
    const select = Object.assign(el("select"), { id: "dashboard-var" });
    select.append(...values.map((v, i) => Object.assign(el("option", "", String(v)), { value: i })));
    select.selectedIndex = Math.max(values.findIndex((v) => String(v) === want), 0);
    select.addEventListener("change", reload);
    const field = el("div", "field field-range");
    field.append(Object.assign(el("label", "", attribute), { htmlFor: "dashboard-var" }), select);
    $("range-field").before(field);
  }

  function open(found) {
    opened = found;
    $("dashboards-title").className = "";
    $("dashboards-title").textContent = found.title;
    document.title = `${found.title} · Dashboards · tinyobserve`;
    body.form.hidden = !found.panels.length;
    applyRange(found);
    if (found.variable) variableField(found.variable);
    cards = found.panels.map(buildCard);
    const nodes = [];
    for (const p of cards) {
      if (p.panel.kind !== "value") {
        nodes.push(p.card);
        continue;
      }
      let row = nodes.at(-1);
      if (!row?.classList.contains("tile-row")) nodes.push((row = el("div", "tile-row")));
      row.append(p.card);
    }
    body.grid.replaceChildren(...nodes);
    body.grid.hidden = !cards.length;
    if (cards.length) {
      reload();
      return;
    }
    showNotice("No panels", "This dashboard has no panels yet. Add one in the config file.");
    setStatus("");
    updateNav();
  }

  function render() {
    const name = new URLSearchParams(location.search).get("name");
    const title = $("dashboards-title");
    controller?.abort();
    opened = null;
    discard();
    $("dashboard-var")?.parentNode.remove();
    body.panel.hidden = body.notice.hidden = body.form.hidden = body.grid.hidden = true;
    body.list.hidden = name !== null;
    body.back.hidden = name === null;
    title.className = "visually-hidden";
    title.textContent = "Dashboards";
    if (name !== null) {
      const found = dashboards.find((dashboard) => dashboard.name === name);
      if (found) {
        open(found);
        return;
      }
      showNotice("Dashboard not found", `No dashboard is named "${name}" in the config. It may have been renamed.`);
      setStatus("");
      return;
    }
    if (!dashboards.length) {
      showNotice(
        "No dashboards yet",
        "Dashboards are defined in the tinyobserve config file. See the commented example in deploy/config.example.toml, then reload tinyobserve.",
      );
      setStatus("");
      return;
    }
    body.list.replaceChildren(
      ...dashboards.map((dashboard) => {
        const link = el("a");
        link.href = "/dashboards?name=" + encodeURIComponent(dashboard.name);
        link.append(el("span", "dashboard-title", dashboard.title), el("span", "dashboard-count", plural(dashboard.panels.length, "panel")));
        const li = el("li");
        li.append(link);
        return li;
      }),
    );
    setStatus(plural(dashboards.length, "dashboard") + ".");
  }

  function fatal(sentence) {
    controller?.abort();
    opened = null;
    body.list.hidden = body.back.hidden = body.notice.hidden = body.form.hidden = body.grid.hidden = true;
    body.panel.querySelector("p").textContent = sentence;
    body.panel.hidden = false;
    setStatus("The dashboards did not load.");
    body.panel.querySelector("h2").focus();
  }

  async function definitions() {
    controller?.abort();
    const mine = new AbortController();
    controller = mine;
    body.panel.hidden = true;
    setStatus("Loading dashboards…");
    try {
      const response = await post("/api/dashboards", {}, mine.signal);
      if (response.status === 401) {
        showSignin(flag() ? SESSION_ENDED : "");
        return;
      }
      showView("dashboards");
      if (!response.ok) {
        const sentence = await failure(response, "request");
        if (!mine.signal.aborted) fatal(sentence);
        return;
      }
      const data = parseExact(await response.text());
      for (const d of data.dashboards) {
        for (const p of d.panels) for (const k of Object.keys(p.query.attributes ?? {})) exact(p.query.attributes, k);
        for (const i of d.variable?.values.keys() ?? []) exact(d.variable.values, String(i));
      }
      dashboards = data.dashboards;
      render();
    } catch (err) {
      if (mine.signal.aborted) return;
      showView("dashboards");
      fatal(NETWORK_ERROR);
    }
  }

  const start = () => {
    if (!built) {
      built = true;
      build();
    }
    definitions();
  };
  start.reset = () => {
    controller?.abort();
    dashboards = null;
    opened = null;
    discard();
    if (built) {
      body.list.replaceChildren();
      body.grid.replaceChildren();
    }
  };
  return start;
})();
