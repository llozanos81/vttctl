# Vendored files

Served by the /admin agent from `/admin/vendor/`, embedded in the binary,
so the page loads nothing from other sites (CSP `'self'`).

| File | Package | npm integrity of the package tarball |
|---|---|---|
| xterm.js, xterm.css | @xterm/xterm 6.0.0 (lib/xterm.js, css/xterm.css) | sha512-TQwDdQGtwwDt+2cgKDLn0IRaSxYu1tSUjgKarSDkUM0ZNiSRXFpjxEsvc/Zgc5kq5omJ+V0a8/kIM2WD3sMOYg== |
| addon-fit.js | @xterm/addon-fit 0.11.0 (lib/addon-fit.js) | sha512-jYcgT6xtVYhnhgxh3QgYDnnNMYTcf8ElbxxFzX0IZo+vabQqSPAjC3c1wJrKB5E19VwQei89QCiZZP86DCPF7g== |
| signika-latin-{400,600}-normal.woff2 | @fontsource/signika 5.3.1 (files/) | sha512-JTFtDNL/p8PgjXdmX8g7rNzR7M8yqzpXmM5p7OCZ1F1FNYyYvjf3XPbwRSC2KgFjaPMhcXCDq4b2MV8NGolDKw== |
| amiri-latin-{400,700}-normal.woff2 | @fontsource/amiri 5.3.1 (files/) | sha512-WJyNWpCMseN5D6Mazjw+4uomW6pf5dceZ4s+O8Rgpx1a1wrUxphOltmY9PYvuQWULWPKu5bswfmcX+vD5uRKVQ== |
| cinzel-latin-700-normal.woff2 | @fontsource/cinzel 5.3.1 (files/) | sha512-ufbWVewK5gDCQ2PFu4JX2jQ6IQxXyyLfcLBTHew8DXnF20/sXwewVK/mE1awA4/c03zKSJk5L/YxwEwcBRXmzg== |
| fa-solid-900.woff2 | @fortawesome/fontawesome-free 7.3.1 (webfonts/) | sha512-wmglKKPDIkgV3aWlZzWECCPoGIkYCulzBwxG9+w7rc5BGapZ6cPMpoPOT8k36J0Ni7PPX6c/rsoMWfS4d1MUMg== |

Only the `sourceMappingURL` comment lines were removed from the xterm
files; the fonts are copied unchanged (Latin subset, which covers accented
letters). Licenses: MIT (LICENSE.xterm), SIL Open Font License 1.1
(LICENSE.signika, LICENSE.amiri, LICENSE.cinzel, and the Font Awesome
Free font in LICENSE.fontawesome). The fonts stand in for the commercial
ones on foundryvtt.com: Cinzel for Modesto Condensed, Font Awesome Free
for Font Awesome Pro. Icons are chosen in admin.html by codepoint (the
`--fa` values in the package's css/all.css). To update: `npm pack @xterm/xterm@<v> @xterm/addon-fit@<v>`,
check `npm view <pkg>@<v> dist.integrity` against the tarball, copy the
same files and update this table.

SHA-256 of the files as committed:

```
98d0973151aff2991d335b1adbbdac2e14da26341abe329d677d4c0034402bdf  xterm.js
854a7c0fb70e8b1a083c16797ab827299fb18744f5ad34f227b48337e33293c6  xterm.css
4df3789fa7bff5d545ba38462a8cd2f7460ba971021bce3f81c2870f937a201e  addon-fit.js
d600850a2b0f3d862559d0bb040bca877e0f75cf9ee71a893bbd5089a224e3cd  amiri-latin-400-normal.woff2
f53eb332acb23ec7e09e2487909c56cf841d649c970084d6a74d82aa9534f737  amiri-latin-700-normal.woff2
9c30f1c5690904243f9b247a26564b7eec660c270d63a4faa5a850b40ed610dd  signika-latin-400-normal.woff2
a6bc91ae1f9732de67c688ddcee8dd33c635214ca5565f91f7ae379941977e00  signika-latin-600-normal.woff2
8efa224fe70fef188a39c095e218b81fd31061809f2752537e33a9ec7b9c2263  cinzel-latin-700-normal.woff2
24e5fae26b41c08b2df81c91669f5aaae71d81a84a4713fc56b5c621b78dd456  fa-solid-900.woff2
```

`TestVendoredFilesMatchTheirChecksums` fails if a file is missing from
this list or differs from it.
