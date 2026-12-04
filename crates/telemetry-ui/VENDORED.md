# Vendored files

## assets/uplot.js

- Package: uplot, version 1.6.32, MIT licence (copyright Leon Sorokin).
- Upstream: https://registry.npmjs.org/uplot/-/uplot-1.6.32.tgz, file `package/dist/uPlot.iife.min.js`.
- sha256 of the upstream file: `19c8d4c6ad88929a79f4ae49d6f7161566dfd0ba3d15cc495e974f787eb78f1f`
- sha256 of the vendored file: `7dd49d6451d91734ecc4c6d849978be65283bd396d5a0f802c9e84d0847e0cc2`
- Change: line 1 (the banner with a project URL) is replaced by a comment holding the MIT copyright and permission notice. The rest is byte for byte.
- On upgrade: charts.js keeps uPlot's document `mouseup` listener through `cursor.bind.mouseup`, so it can remove it when a chart is destroyed mid-press (#264). Check that uPlot still binds `mouseup` only on `document`, and rerun the e2e test that counts `mouseup` listeners.
