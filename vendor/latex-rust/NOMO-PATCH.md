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

Nomo's formula compatibility changes (2026-12-24)

- Keep binomial stacks separate from ruled fractions. Preserve general fraction
  delimiters, rule width, math style and continued fraction alignment through
  parsing, layout and serialization.
- Support the four modular arithmetic forms, math atom classes, operator spacing,
  additional relations, named delimiters, `\middle`, explicit lengths, rules
  and `\smash`. Stretch single and double bars to match their contents. Give
  whitespace-only SVGs a nonzero viewport without adding visible marks.
- Interpret vertical alignment, row spacing, repeated array columns and empty
  `@{}` separators. Handle starred, aligned and compact matrix environments,
  including numbering and script styles. Repeated preamble expansion is bounded
  at 1,024 entries. Padded grids share a budget of 65,536 cells per formula
  because short repeat expressions and uneven rows can require large grids.
- Regression tests in `src-gpui/src/embeds_math_tests.rs` exercise the host SVG
  path and check layout dimensions, AST round trips and invalid input.

Nomo's math styles and extensible symbol changes (2026-12-24)

- Parse `\mathchoice` as four branches and lay out only the selected list in
  the local style, including cramped fractions and nested scripts. Preserve all
  four alternatives when cloning and serializing.
- Add multiple and dotted integrals, compound limits and uppercase Greek
  variants. Keep a narrow subscript from clipping a slanted integral.
- Handle math and text font resets, scoped `\bf` and `\rm`, and `\frak`.
  Text font commands preserve spaces and nested styles. Older documents used
  braced text font commands as math alphabets. If a math-only command or
  subscript makes such a body invalid text, the bounded math parser can
  still read it. Explicit inline math remains part of the text run.
- Size annotated arrows from both labels, preserving relation spacing. Use
  glyph heads and a continuous rule for straight extenders in arrows and
  braces. Reuse the measured labels rather than laying them out twice.
- Keep array rules continuous with room for ascenders and descenders. Center
  negation marks by their ink bounds and leave clearance at the radical hook.

Nomo's control space handling (2026-12-28)

- Share `trim_math` with the host's formula cache. Preserve the first ASCII
  whitespace after an odd run of trailing backslashes and keep a genuinely
  dangling backslash invalid.
- In math and text, treat escaped whitespace including CRLF and following
  indentation as one control space. Matrix row breaks still use `\\`.

Nomo's optimization operators and math symbols (2026-12-28)

- Lay out `\argmax` and `\argmin` as two upright words separated by a thin
  space. Use the local math style for limits unless explicitly overridden.
- Use `\boldsymbol` alphabets for `\bm` letters and digits, and bold upright
  faces for named operators. For single symbols without a bold face, the
  SVG backend strokes the original outline once, keeping its spacing class.
- Center `\mathclap` with zero advance and preserve its vertical dimensions.
  When an entire sum limit uses `\mathclap`, stack the limits above and
  below the local-sized sum to avoid overlapping adjacent inline content.
  Explicit `\limits`, `\nolimits` and `\displaylimits` always take priority.
- Include horizontal ink overhangs in the SVG viewport during emission.
  Glyph bounds share the existing per-formula path cache.

The small manifest omits upstream development dependencies, examples and benches;
production dependency versions and features are unchanged. The root Cargo patch
pins this copy, and it is excluded from workspace members. Keep the upstream
licenses, font OFL, data headers and NOTICE with this source. Before updating the
dependency, review the local changes against upstream parsing, layout and rendering.
