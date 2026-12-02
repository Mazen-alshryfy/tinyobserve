window.routeDashboards = (() => {
  "use strict";

  let built = false;
  let controller = null;
  let dashboards = null;
  let body = null;

  const plural = (n, word) => `${n} ${word}${n === 1 ? "" : "s"}`;

  function build() {
    const notice = Object.assign(el("div", "notice"), { hidden: true });
    notice.append(el("h2"), el("p"));
    const panel = Object.assign(el("div", "error-panel"), { hidden: true });
    panel.setAttribute("role", "alert");
    const retry = Object.assign(el("button", "button", "Try again"), { type: "button" });
    retry.addEventListener("click", load);
    panel.append(Object.assign(el("h2", "", "Can't load the dashboards"), { tabIndex: -1 }), el("p"), retry);
    const back = Object.assign(el("a", "dashboard-back", "All dashboards"), { href: "/dashboards", hidden: true });
    body = { notice, panel, back, list: Object.assign(el("ul", "dashboard-list"), { hidden: true }) };
    $("dashboards-main").append(back, notice, panel, body.list);
  }

  function showNotice(heading, text) {
    body.notice.firstChild.textContent = heading;
    body.notice.lastChild.textContent = text;
    body.notice.hidden = false;
  }

  function render() {
    const name = new URLSearchParams(location.search).get("name");
    const title = $("dashboards-title");
    body.panel.hidden = body.notice.hidden = true;
    body.list.hidden = name !== null;
    body.back.hidden = name === null;
    title.className = "visually-hidden";
    title.textContent = "Dashboards";
    if (name !== null) {
      const found = dashboards.find((dashboard) => dashboard.name === name);
      if (!found) {
        showNotice("Dashboard not found", `No dashboard is named "${name}" in the config file.`);
        setStatus("Dashboard not found.");
        return;
      }
      title.className = "";
      title.textContent = found.title;
      setStatus(plural(found.panels.length, "panel") + ".");
      return;
    }
    if (!dashboards.length) {
      showNotice("No dashboards yet", "Define one in the config file, then restart tinyobserve. See deploy/config.example.toml for an example.");
      setStatus("No dashboards.");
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

  function fail(sentence) {
    body.list.hidden = body.back.hidden = body.notice.hidden = true;
    body.panel.querySelector("p").textContent = sentence;
    body.panel.hidden = false;
    setStatus("The dashboards did not load.");
    body.panel.querySelector("h2").focus();
  }

  async function load() {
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
      if (!response.ok) return fail(await failure(response, "request"));
      dashboards = (await response.json()).dashboards;
      render();
    } catch (err) {
      if (mine.signal.aborted) return;
      showView("dashboards");
      fail(NETWORK_ERROR);
    }
  }

  const start = () => {
    if (!built) {
      built = true;
      build();
    }
    load();
  };
  start.reset = () => {
    controller?.abort();
    dashboards = null;
    if (built) body.list.replaceChildren();
  };
  return start;
})();
