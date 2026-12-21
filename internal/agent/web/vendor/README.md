# Vendored files

Served by the /admin agent from `/admin/vendor/`, embedded in the binary,
so the page loads nothing from other sites (CSP `'self'`).

| File | Package | npm integrity of the package tarball |
|---|---|---|
| xterm.js, xterm.css | @xterm/xterm 6.0.0 (lib/xterm.js, css/xterm.css) | sha512-TQwDdQGtwwDt+2cgKDLn0IRaSxYu1tSUjgKarSDkUM0ZNiSRXFpjxEsvc/Zgc5kq5omJ+V0a8/kIM2WD3sMOYg== |
| addon-fit.js | @xterm/addon-fit 0.11.0 (lib/addon-fit.js) | sha512-jYcgT6xtVYhnhgxh3QgYDnnNMYTcf8ElbxxFzX0IZo+vabQqSPAjC3c1wJrKB5E19VwQei89QCiZZP86DCPF7g== |

Only the `sourceMappingURL` comment lines were removed. License: MIT
(LICENSE.xterm). To update: `npm pack @xterm/xterm@<v> @xterm/addon-fit@<v>`,
check `npm view <pkg>@<v> dist.integrity` against the tarball, copy the
same files and update this table.

SHA-256 of the files as committed:

```
98d0973151aff2991d335b1adbbdac2e14da26341abe329d677d4c0034402bdf  xterm.js
854a7c0fb70e8b1a083c16797ab827299fb18744f5ad34f227b48337e33293c6  xterm.css
4df3789fa7bff5d545ba38462a8cd2f7460ba971021bce3f81c2870f937a201e  addon-fit.js
```
