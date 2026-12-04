export function parkFirstJson(page, ...paths) {
  return page.addInitScript((paths) => {
    const json = Response.prototype.json;
    const seen = new Set();
    const releases = [];
    window.parked = [];
    window.release = () => releases.forEach((go) => go());
    Response.prototype.json = function () {
      const path = paths.find((p) => this.url.endsWith(p));
      if (!path || this.ok || seen.has(path)) return json.call(this);
      seen.add(path);
      const read = json.call(this).then((value) => new Promise((go) => releases.push(() => go(value))));
      window.parked.push(read);
      return read;
    };
  }, paths);
}
