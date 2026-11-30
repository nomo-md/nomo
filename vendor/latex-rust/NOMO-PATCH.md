# Nomo math renderer patches

This directory contains the production sources, data, font and notices from
`latex-rust` 3.0.1, crates.io checksum
`2250132fbda62040ccba5ede9336add3257c76fe004f016d929926bf7530e9b6`.
Upstream: https://github.com/jscarr64/latex-rust

Nomo's changes (2026-10-29):

- Add `layout_with_glyph_fallback`, a borrowed resolver for glyphs missing from
  the math face. The original layout APIs retain their strict behavior.
- Carry a shared host outline through glyph boxes and both clone paths. The host
  supplies real advance, ink bounds and font units; TeX applies script scaling,
  fractions, spacing, colors and baselines as before. Empty outlines represent
  measured whitespace.
- Emit host outlines through the SVG backend. They must be trusted numeric path
  data from a font parser, never arbitrary document XML. Optional PNG/egui entry
  points explicitly reject these outlines; Nomo rasterizes the SVG with resvg.
- Keep host caches outside this crate, scoped to one formula. No system fonts,
  document text, callbacks or new global cache are retained here.

Nomo's operator and math style changes (2026-11-29):

- Preserve custom operator names, explicit limits placement and four math style
  declarations in the AST and its LaTeX serialization. Built-in named operators
  share their defaults across parsing, layout and serialization.
- Resolve limits at the local math style, including fractions, matrix cells
  and nested scripts. Style declarations change subsequent atoms in the same
  list, including inter-atom spacing. Upper and lower scripts use their
  respective TeX styles. Both glyph size and placement use the current face's
  OpenType math metrics.
- Production still uses bundled STIX Two Math. Font comparisons use the same
  layout and SVG renderer with another math face supplied by the caller.

The small manifest omits upstream development dependencies, examples and benches;
production dependency versions and features are unchanged. The root Cargo patch
pins this copy, and it is excluded from workspace members. Keep the upstream
licenses, font OFL, data headers and NOTICE with this source. Before updating the
dependency, review both local patches against upstream glyph fallback and math layout.
