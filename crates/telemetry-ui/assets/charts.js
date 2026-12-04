window.makeChart = (() => {
  "use strict";

  const DASHES = [[], [8, 4], [2, 4]];
  const DASH_STYLES = ["solid", "dashed", "dotted"];

  function groupName(labels, metric) {
    const pairs = Object.entries(labels);
    if (!pairs.length) return metric;
    const text = (v) => (v === null ? "(none)" : typeof v === "string" ? v : JSON.stringify(v));
    return pairs.map(([key, value]) => `${key}=${text(value)}`).join(", ");
  }

  function fmt(value, unit) {
    if (value === null) return "no value";
    const r = Number(value.toPrecision(3));
    const a = Math.abs(r);
    const [div, prefix] = a >= 1e9 ? [1e9, "G"] : a >= 1e6 ? [1e6, "M"] : a >= 1e4 ? [1e3, "k"] : [1, ""];
    return [Number((r / div).toPrecision(3)), prefix, unit].filter((part) => part !== "").join(" ");
  }

  function unitLabel(unit, agg, kind) {
    const base = unit === "1" ? "" : unit.replace(/^\{(.*)\}$/, "$1");
    return agg === "rate" ? (base && kind !== "summary" ? base + "/s" : "per second") : base;
  }

  function isolated(values) {
    const empty = (i) => values[i] === null || values[i] === undefined;
    return values.flatMap((_, i) => (!empty(i) && empty(i - 1) && empty(i + 1) ? [i] : []));
  }

  function paint(group) {
    const on = group.slot >= 0;
    group.sample.style.borderTop = `var(--chart-line) ${DASH_STYLES[group.slot % 3]} ${on ? `var(--color-series-${group.slot + 1})` : "transparent"}`;
  }

  return Object.assign((box) => {
    let view = null;
    let plot = null;
    let release = null;

    const unitHint = el("p", "hint");
    unitHint.hidden = true;
    const chart = el("div", "chart");
    chart.setAttribute("role", "img");
    const readout = el("p", "readout");
    const legend = el("ul", "legend");
    const moreLegend = el("ul", "legend");
    const moreSummary = el("summary");
    const more = el("details", "more-filters");
    more.append(moreSummary, moreLegend);
    const tableBox = el("div", "table-box");
    tableBox.setAttribute("role", "region");
    tableBox.setAttribute("aria-label", "Data table");
    tableBox.tabIndex = 0;
    const table = el("details", "more-filters");
    table.append(el("summary", "", "Show data as a table"), tableBox);
    box.classList.add("chart-box");
    box.append(unitHint, chart, readout, legend, more, table);

    function when(ms, partial) {
      const date = new Date(ms);
      return (view.multiDay ? day(date).slice(5) + " " : "") + clock(date).slice(0, 5) + (partial ? " (in progress)" : "");
    }

    function inProgress(i) {
      return view.partial && i === view.xs.length - 1;
    }

    function showAt(idx) {
      readout.textContent = idx === null ? "Latest values" : "At " + when(view.xs[idx] * 1000, inProgress(idx));
      for (const group of view.groups) {
        const value = idx === null ? group.values.findLast((v) => v !== null) ?? null : group.values[idx];
        group.value.textContent = fmt(value, view.unit);
      }
    }

    function toggle(group, check) {
      const used = new Set(view.groups.map((g) => g.slot));
      if (check.checked) {
        const free = [0, 1, 2, 3, 4, 5, 6, 7].find((slot) => !used.has(slot));
        if (free === undefined) {
          check.checked = false;
          setStatus("Up to 8 lines at once. Uncheck one first.");
          return;
        }
        group.slot = free;
      } else {
        group.slot = -1;
      }
      paint(group);
      draw();
    }

    function item(group) {
      const check = el("input");
      check.type = "checkbox";
      check.checked = group.slot >= 0;
      check.addEventListener("change", () => toggle(group, check));
      group.sample = el("span", "sample");
      group.sample.setAttribute("aria-hidden", "true");
      group.value = el("span", "gval");
      paint(group);
      const label = el("label");
      label.append(check, group.sample, " ", el("span", "gname", group.name), " ", group.value);
      const li = el("li");
      li.append(label);
      return li;
    }

    function buildTable(drawn, summary) {
      const grid = el("table");
      grid.append(el("caption", "", summary));
      const head = el("tr");
      head.append(Object.assign(el("th", "", "Time"), { scope: "col" }));
      for (const group of drawn) head.append(Object.assign(el("th", "", group.name), { scope: "col" }));
      grid.append(head);
      view.xs.forEach((x, i) => {
        const row = el("tr");
        row.append(Object.assign(el("th", "", when(x * 1000, inProgress(i))), { scope: "row" }));
        for (const group of drawn) row.append(el("td", group.values[i] === null ? "muted" : "", fmt(group.values[i], view.unit)));
        grid.append(row);
      });
      tableBox.replaceChildren(grid);
    }

    function drop() {
      document.removeEventListener("mouseup", release);
      release = null;
      plot?.destroy();
    }

    function draw() {
      if (!view || !window.uPlot) return;
      drop();
      const drawn = view.groups.filter((group) => group.slot >= 0).sort((a, b) => a.slot - b.slot);
      const style = getComputedStyle(document.documentElement);
      const token = (name) => style.getPropertyValue(name).trim();
      const font = `${parseFloat(token("--text-small")) * parseFloat(style.fontSize)}px ${token("--font-sans")}`;
      const axis = { stroke: token("--color-text-muted"), font, grid: { stroke: token("--color-grid"), width: 1 }, ticks: { stroke: token("--color-border"), width: 1 } };
      const { query } = view;
      const span = query.when ?? "between " + between(nanos(query.span[0]), nanos(query.span[1]));
      const summary = `${query.title ? query.title + ". " : ""}Chart of ${query.name}, ${query.aggText}${query.by.length ? ", by " + query.by.join(", ") : ""}, ${span}, ${drawn.length} ${drawn.length === 1 ? "line" : "lines"}.`;
      tableBox.setAttribute("aria-label", query.title ? query.title + ", data table" : "Data table");
      chart.setAttribute("aria-label", summary + " Values are in the data table below.");
      const range = (u, min, max) => {
        if (min === null) return [0, 1];
        const pad = (max - min) * 0.1 || 1;
        return min >= 0 ? [0, max > 0 ? max * 1.1 : 1] : [min - pad, max + pad];
      };
      plot = new window.uPlot(
        {
          width: chart.clientWidth,
          height: chart.clientHeight,
          legend: { show: false },
          // uPlot leaves this document listener behind when destroyed mid-press, keeping the plot alive (#264); keep it so drop() can remove it.
          cursor: {
            y: false,
            drag: { x: false, y: false },
            points: { size: 6 },
            bind: { mouseup: (u, target, handler) => (release ??= (e) => e.button === 0 && handler(e)) },
          },
          hooks: { setCursor: [(u) => showAt(u.cursor.idx ?? null)] },
          scales: { y: { range } },
          axes: [{ ...axis, space: 90, values: (u, splits) => splits.map((t) => when(t * 1000)) }, { ...axis, values: (u, splits) => splits.map((v) => fmt(v, "")) }],
          series: [
            {},
            ...drawn.map((group) => {
              const stroke = token(`--color-series-${group.slot + 1}`);
              const points = { show: false, filter: () => isolated(group.values), size: 5, fill: stroke };
              return { label: group.name, stroke, width: parseFloat(token("--chart-line")), dash: DASHES[group.slot % 3], spanGaps: false, points };
            }),
          ],
        },
        [view.xs, ...drawn.map((group) => group.values)],
        chart,
      );
      for (const canvas of chart.querySelectorAll("canvas")) canvas.setAttribute("aria-hidden", "true");
      showAt(null);
      if (table.open) buildTable(drawn, summary);
    }

    const resize = new ResizeObserver(() => plot && chart.clientWidth && plot.setSize({ width: chart.clientWidth, height: chart.clientHeight }));
    resize.observe(chart);
    const dark = window.matchMedia("(prefers-color-scheme: dark)");
    dark.addEventListener("change", draw);
    table.addEventListener("toggle", draw);

    return {
      show(data, query) {
        const lines = data.groups.length;
        const xs = data.timestamps_unix_nano.map((t) => Number(t) / 1e9);
        const groups = data.groups
          .map((g) => ({ name: groupName(g.labels, query.name), values: g.values, max: Math.max(...g.values.filter((v) => v !== null)) }))
          .sort((a, b) => (b.max > a.max) - (b.max < a.max));
        groups.forEach((group, i) => (group.slot = i < 8 ? i : -1));
        const unit = unitLabel(query.unit, query.agg, query.kind);
        view = {
          xs,
          groups,
          query,
          unit,
          partial: xs[xs.length - 1] * 1000 + query.step * 1000 > query.span[1],
          multiDay: query.span[1] - query.span[0] > 86400000,
        };
        legend.replaceChildren(...groups.filter((g) => g.slot >= 0).map(item));
        moreLegend.replaceChildren(...groups.filter((g) => g.slot < 0).map(item));
        more.hidden = lines <= 8;
        moreSummary.textContent = `${lines - 8} more ${lines - 8 === 1 ? "line" : "lines"}`;
        unitHint.textContent = unit;
        unitHint.hidden = !unit;
        box.hidden = false;
        draw();
      },
      clear() {
        drop();
        plot = view = null;
        box.hidden = true;
      },
      destroy() {
        this.clear();
        resize.disconnect();
        dark.removeEventListener("change", draw);
      },
    };
  }, { fmt, unitLabel, groupName });
})();
