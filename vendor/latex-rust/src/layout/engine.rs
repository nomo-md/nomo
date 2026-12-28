//! `MathNode` → `MathBox`. All sizes are [`Dim`](crate::Dim).

use core::cell::{Cell, RefCell};
use core::cmp::Ordering;
use crate::parser::VerticalAlign;

#[path = "engine_walk.rs"]
mod walk;

use crate::atoms::symbol_atom_kind;
use crate::color::Color;
use crate::dim::Dim;
use crate::error::Error;
use crate::font::MathFont;
use crate::layout::metrics::MathParams;
use crate::layout::numbering::NumberingState;
use crate::layout::space::{atom_space_mu, convert_bin, space_width};
use crate::layout::style::MathStyle;
use crate::layout::{BoxContent, GlyphFallback, MathBox};
use crate::parser::DEFAULT_MAX_NESTING_DEPTH;
use crate::parser::{
    AccentKind, AtomKind, ColSpec, DelimSize, Delimiter, EnvRow, FracStyle, LimitPlacement,
    MathGroup, MathLength, MathNode, MatrixStyle, OperatorSpec, PhantomKind, SpaceKind, TextItem,
    TextRun, TextStyle,
};
use crate::style_map::styled_char;
use crate::symbols::lookup;

const DEFAULT_LAYOUT_EM_SIZE_PT: i64 = 10;
const TEX_DELIMITER_FACTOR_NUM: i64 = 901;
const TEX_DELIMITER_FACTOR_DEN: i64 = 500;
const TEX_DELIMITER_SHORTFALL_PT: i64 = 5;
const TEX_ARRAY_COLSEP_PT: i64 = 5;
const TEX_MIN_ALIGN_SEP_PT: i64 = 10;
const TEX_BASELINE_SKIP_PT: i64 = 12;
const TEX_JOT_PT: i64 = 3;
const TEX_LINE_SKIP_PT: i64 = 1;

/// Lay out `node` in `style` using STIX Two Math metrics.
///
/// Every dimension on the returned [`MathBox`] is a [`Dim`](crate::Dim). Missing
/// glyphs and unsupported constructs are errors — never a substitute glyph.
///
/// # Arguments
///
/// * `node` — parsed math tree.
/// * `font` — face providing MATH constants and glyph metrics.
/// * `style` — TeX math style (`Display`, `Text`, scripts).
///
/// # Returns
///
/// A box tree ready for SVG, PNG, or egui emission.
///
/// # Errors
///
/// * [`Error::Font`] — glyph missing from the face.
/// * [`Error::Unsupported`] — construct or MATH table the engine will not fake.
/// * [`Error::Malformed`] — invalid structure discovered during layout.
///
/// # Examples
///
/// ```
/// use latex_rust::{layout, parse, MathFont, MathStyle};
///
/// let ast = parse(r"\frac{1}{2}").unwrap();
/// let font = MathFont::stix_two_math().unwrap();
/// let boxed = layout(&ast, &font, MathStyle::Text).unwrap();
/// assert!(!boxed.width.is_zero());
/// ```
pub fn layout(node: &MathNode, font: &MathFont, style: MathStyle) -> Result<MathBox, Error> {
    let mut state = NumberingState::default();
    layout_impl(
        node,
        font,
        style,
        &mut state,
        DEFAULT_MAX_NESTING_DEPTH,
        &Dim::from_i64(DEFAULT_LAYOUT_EM_SIZE_PT),
        None,
    )
}

/// Lay out `node` using an explicit physical root em size in TeX points.
///
/// Returned dimensions remain normalized em units. The physical root em is
/// used only to normalize absolute TeX dimensions such as
/// `\delimitershortfall` and AMSMath spacing constants.
///
/// # Errors
///
/// Same as [`layout`], plus [`Error::InvalidOption`] when `em_size_pt` is not
/// positive.
pub fn layout_with_em_size_pt(
    node: &MathNode,
    font: &MathFont,
    style: MathStyle,
    em_size_pt: &Dim,
) -> Result<MathBox, Error> {
    let mut state = NumberingState::default();
    layout_impl(
        node,
        font,
        style,
        &mut state,
        DEFAULT_MAX_NESTING_DEPTH,
        em_size_pt,
        None,
    )
}

/// Lay out with a caller-owned equation counter and `\label` / `\ref` table.
///
/// # Arguments
///
/// * `node` — parsed math tree.
/// * `font` — face providing MATH constants and glyph metrics.
/// * `style` — TeX math style.
/// * `state` — counter and label map; survives across calls.
///
/// # Returns
///
/// A box tree. Numbers assigned for this tree are recorded in `state`.
///
/// # Errors
///
/// Same as [`layout`].
///
/// # Examples
///
/// ```
/// use latex_rust::{layout_with_numbering, parse, MathFont, MathStyle, NumberingState};
///
/// let ast = parse(r"\begin{equation}x\end{equation}").unwrap();
/// let font = MathFont::stix_two_math().unwrap();
/// let mut state = NumberingState::default();
/// let boxed = layout_with_numbering(&ast, &font, MathStyle::Display, &mut state).unwrap();
/// assert!(!boxed.width.is_zero());
/// ```
pub fn layout_with_numbering(
    node: &MathNode,
    font: &MathFont,
    style: MathStyle,
    state: &mut NumberingState,
) -> Result<MathBox, Error> {
    layout_impl(
        node,
        font,
        style,
        state,
        DEFAULT_MAX_NESTING_DEPTH,
        &Dim::from_i64(DEFAULT_LAYOUT_EM_SIZE_PT),
        None,
    )
}

/// Lay out with caller-owned numbering and an explicit physical root em size
/// in TeX points.
///
/// Returned dimensions remain normalized em units. `em_size_pt` is used only
/// to normalize absolute TeX dimensions.
///
/// # Errors
///
/// Same as [`layout_with_em_size_pt`].
pub fn layout_with_numbering_and_em_size_pt(
    node: &MathNode,
    font: &MathFont,
    style: MathStyle,
    state: &mut NumberingState,
    em_size_pt: &Dim,
) -> Result<MathBox, Error> {
    layout_impl(
        node,
        font,
        style,
        state,
        DEFAULT_MAX_NESTING_DEPTH,
        em_size_pt,
        None,
    )
}

/// Lay out with an explicit nesting limit instead of
/// [`DEFAULT_MAX_NESTING_DEPTH`](crate::DEFAULT_MAX_NESTING_DEPTH).
///
/// Use the same limit given to [`ParseOptions::with_max_depth`](crate::ParseOptions::with_max_depth),
/// so that every tree the parser accepts can also be laid out.
///
/// # Errors
///
/// Same as [`layout`]. A tree nesting deeper than `max_depth` returns
/// [`Error::Unsupported`].
///
/// # Examples
///
/// ```
/// use latex_rust::{layout_with_max_depth, parse, MathFont, MathStyle};
///
/// let ast = parse(r"\frac{1}{2}").unwrap();
/// let font = MathFont::stix_two_math().unwrap();
/// assert!(layout_with_max_depth(&ast, &font, MathStyle::Text, 64).is_ok());
/// assert!(layout_with_max_depth(&ast, &font, MathStyle::Text, 1).is_err());
/// ```
pub fn layout_with_max_depth(
    node: &MathNode,
    font: &MathFont,
    style: MathStyle,
    max_depth: usize,
) -> Result<MathBox, Error> {
    let mut state = NumberingState::default();
    layout_impl(
        node,
        font,
        style,
        &mut state,
        max_depth,
        &Dim::from_i64(DEFAULT_LAYOUT_EM_SIZE_PT),
        None,
    )
}

/// Lay out with an optional host font resolver for glyphs missing from the math face.
/// The resolver is borrowed only for this operation. Existing layout entry points
/// retain their original strict behavior. Host outlines are supported by SVG.
pub fn layout_with_glyph_fallback(
    node: &MathNode, font: &MathFont, style: MathStyle, em_size_pt: &Dim,
    fallback: &GlyphFallback<'_>,
) -> Result<MathBox, Error> {
    let mut state = NumberingState::default();
    layout_impl(node, font, style, &mut state, DEFAULT_MAX_NESTING_DEPTH, em_size_pt, Some(fallback))
}

fn layout_impl(
    node: &MathNode,
    font: &MathFont,
    style: MathStyle,
    state: &mut NumberingState,
    max_depth: usize,
    em_size_pt: &Dim,
    fallback: Option<&GlyphFallback<'_>>,
) -> Result<MathBox, Error> {
    if em_size_pt.is_nan() || !matches!(em_size_pt.cmp(&Dim::zero()), Some(Ordering::Greater)) {
        return Err(Error::InvalidOption {
            what: "em_size_pt must be positive".into(),
        });
    }

    let params = MathParams::from_font(font)?;
    let script_placement = ScriptPlacementParams::from_params(&params);
    let substack = SubstackParams::from_params(&params);
    let delimiter_shortfall = &Dim::from_i64(TEX_DELIMITER_SHORTFALL_PT) / em_size_pt;
    let start = state.collect(node);
    Engine {
        font,
        fallback,
        params,
        script_placement,
        substack,
        delimiter_shortfall,
        root_em_size_pt: em_size_pt.clone(),
        numbers: state,
        idx: Cell::new(start),
        has_smash: Cell::new(false),
        bold: Cell::new(false),
        kids: RefCell::new(Vec::new()),
        kid_i: Cell::new(0),
        arena: RefCell::new(Vec::new()),
        max_depth,
    }
    .layout(node, style)
}

struct Engine<'a> {
    font: &'a MathFont,
    fallback: Option<&'a GlyphFallback<'a>>,
    params: MathParams,
    script_placement: ScriptPlacementParams,
    substack: SubstackParams,
    delimiter_shortfall: Dim,
    root_em_size_pt: Dim,
    numbers: &'a NumberingState,
    idx: Cell<usize>,
    has_smash: Cell<bool>,
    bold: Cell<bool>,
    /// Precomputed children for the node currently being assembled.
    kids: RefCell<Vec<Item>>,
    kid_i: Cell<usize>,
    /// Synthetic nodes built while planning (`\begin{equation}` rows, aligned
    /// prefixes). Each node is boxed so its address stays valid when the
    /// arena vec grows.
    arena: RefCell<Vec<ArenaNode>>,
    /// Deepest nesting accepted.
    max_depth: usize,
}

struct ArenaNode(Box<MathNode>);

struct ScriptPlacementParams {
    subscript_top_max: Dim,
    subscript_baseline_drop_min: Dim,
    superscript_bottom_min: Dim,
    superscript_bottom_max_with_subscript: Dim,
    superscript_baseline_drop_max: Dim,
}

impl ScriptPlacementParams {
    fn from_params(params: &MathParams) -> Self {
        Self {
            subscript_top_max: params.subscript_top_max.clone(),
            subscript_baseline_drop_min: params.subscript_baseline_drop_min.clone(),
            superscript_bottom_min: params.superscript_bottom_min.clone(),
            superscript_bottom_max_with_subscript: params
                .superscript_bottom_max_with_subscript
                .clone(),
            superscript_baseline_drop_max: params.superscript_baseline_drop_max.clone(),
        }
    }
}

struct SubstackParams {
    baseline_skip: Dim,
    line_skip: Dim,
}

impl SubstackParams {
    fn from_params(params: &MathParams) -> Self {
        let script_scale = params.scale(MathStyle::Script);
        Self {
            baseline_skip: &(&params.stack_top_shift_up + &params.stack_bottom_shift_down)
                * &script_scale,
            line_skip: &params.stack_gap_min * &script_scale,
        }
    }
}
struct Item {
    bx: MathBox,
    class: Option<AtomKind>,
}

impl Engine<'_> {
    fn layout(&self, node: &MathNode, style: MathStyle) -> Result<MathBox, Error> {
        let mut tree = self.item(node, style)?.bx;
        if self.has_smash.get() {
            include_vertical_ink(&mut tree);
        }
        Ok(tree)
    }

    /// Lay out `node`, refusing to descend past `max_depth`.
    ///
    /// The walk is an explicit heap stack. A tree `parse` accepts — including
    /// one built at a raised `max_depth` — does not grow the caller's stack
    /// with the tree.
    fn item(&self, node: &MathNode, style: MathStyle) -> Result<Item, Error> {
        self.drive(node, style)
    }

    fn item_inner(&self, node: &MathNode, style: MathStyle) -> Result<Item, Error> {
        match node {
            MathNode::Atom(c, k) => {
                let bx = self.math_symbol(math_italic(math_char(*c)), style)?;
                Ok(Item {
                    bx,
                    class: Some(*k),
                })
            }
            MathNode::Symbol(name) => {
                let ch = math_italic(symbol_char(name)?);
                let bx = self.math_symbol(ch, style)?;
                Ok(Item {
                    bx,
                    class: Some(symbol_class(name)),
                })
            }
            MathNode::Middle(_) => Err(Error::Parse(crate::ParseError::UnmatchedDelimiter)),
            MathNode::Row(items) => self.row(items, style),
            MathNode::Choice(_) => self.take_item(),
            MathNode::Fraction(kind, _, _) => {
                let style = frac_math_style(*kind, style);
                match kind {
                    FracStyle::Binom | FracStyle::Dbinom | FracStyle::Tbinom => {
                        let stack = self.fraction(*kind, style, Some(Dim::zero()))?;
                        self.delimited(&Delimiter::Char('('), stack.bx, &Delimiter::Char(')'), style)
                    }
                    _ => self.fraction(*kind, style, None),
                }
            }
            MathNode::Genfrac(spec, _, _) => {
                let style = spec.style.unwrap_or(style);
                let rule = spec.thickness.as_ref().map(|width| self.length(width, style));
                let stack = self.fraction(FracStyle::Frac, style, rule)?;
                if matches!((&spec.left, &spec.right), (Delimiter::Empty, Delimiter::Empty)) {
                    Ok(stack)
                } else {
                    self.delimited(&spec.left, stack.bx, &spec.right, style)
                }
            }
            MathNode::Radical(deg, rad) => self.radical(deg.as_deref(), rad, style),
            MathNode::Superscript(base, exp) => self.scripts(base, None, Some(exp), style),
            MathNode::Subscript(base, sub) => self.scripts(base, Some(sub), None, style),
            MathNode::SubSup(base, sub, exp) => self.scripts(base, Some(sub), Some(exp), style),
            MathNode::Delimited(open, body, close) => match middle_row(body) {
                Some(items) => self.delimited_parts(open, items, close, style),
                None => self.delimited(open, self.take_box()?, close, style),
            },
            MathNode::SizedDelim(d, size, k) => {
                let needed = self.explicit_delim_span(*size, style);
                Ok(Item {
                    class: Some(*k),
                    bx: self.delim_box(d, &needed, style)?,
                })
            }
            MathNode::Bmod => Ok(Item {
                class: Some(AtomKind::Bin),
                bx: self.text_run("mod", TextStyle::Rm, style)?.bx,
            }),
            MathNode::Group(kind, _) => self.math_group(*kind, style),
            MathNode::Rule(size) => {
                let width = self.length(&size.0, style);
                let height = self.length(&size.1, style);
                let mut bx = MathBox::rule(width, height, Dim::zero());
                if !bx.width.cmp(&Dim::zero()).is_some_and(|o| o.is_gt())
                    || !bx.height.cmp(&Dim::zero()).is_some_and(|o| o.is_gt())
                {
                    bx.content = BoxContent::Empty;
                }
                Ok(Item { bx, class: Some(AtomKind::Ord) })
            }
            MathNode::Space(kind) => Ok(Item {
                bx: MathBox::kern(self.space_dim(kind, style)),
                class: None,
            }),
            MathNode::Strut(h, d) => {
                let s = self.params.scale(style);
                Ok(Item {
                    bx: MathBox {
                        width: Dim::zero(),
                        height: h * &s,
                        depth: d * &s,
                        italic: Dim::zero(),
                        shift: Dim::zero(),
                        content: BoxContent::Empty,
                    },
                    class: Some(AtomKind::Ord),
                })
            }
            MathNode::Phantom(kind, inner) => {
                let mut bx = self.take_box()?;
                match kind {
                    PhantomKind::Full => bx.content = BoxContent::Empty,
                    PhantomKind::Vertical => {
                        bx.width = Dim::zero();
                        bx.content = BoxContent::Empty;
                    }
                    PhantomKind::Horizontal => {
                        bx.height = Dim::zero();
                        bx.depth = Dim::zero();
                        bx.content = BoxContent::Empty;
                    }
                }
                Ok(Item {
                    class: class_of(inner, style),
                    bx,
                })
            }
            MathNode::Text(run, ts) => self.text_items(run, *ts, style),
            MathNode::Operator(name, display) => self.builtin_operator(
                name,
                LimitPlacement::default_for(*display),
                None,
                None,
                style,
            ),
            MathNode::ConfiguredOperator {
                name,
                custom,
                placement,
            } => self.operator(
                OperatorSpec {
                    name,
                    custom: *custom,
                    placement: *placement,
                    bold: self.bold.get(),
                },
                None,
                None,
                style,
            ),
            MathNode::Sum(lo, hi) => self.builtin_operator(
                "sum",
                sum_placement(lo.as_deref(), hi.as_deref(), style),
                lo.as_deref(),
                hi.as_deref(),
                style,
            ),
            MathNode::Product(lo, hi) => self.builtin_operator(
                "prod",
                LimitPlacement::Display,
                lo.as_deref(),
                hi.as_deref(),
                style,
            ),
            MathNode::Integral(kind, lo, hi) => self.builtin_operator(
                kind.gold(),
                LimitPlacement::Side,
                lo.as_deref(),
                hi.as_deref(),
                style,
            ),
            MathNode::Limit(lo) => {
                self.builtin_operator("lim", LimitPlacement::Display, lo.as_deref(), None, style)
            }
            MathNode::Style(_) => Ok(Item {
                bx: MathBox::empty(),
                class: None,
            }),
            MathNode::OverUnder(_, over, under) => {
                let Item { bx, class } = self.take_item()?;
                let top = over.as_ref().map(|_| self.take_box()).transpose()?;
                let bottom = under.as_ref().map(|_| self.take_box()).transpose()?;
                let label_width = top.iter().chain(&bottom)
                    .fold(Dim::zero(), |width, label| width.max(&label.width));
                let mut base = bx;
                if matches!(base.content, BoxContent::Glyph { ch: '⟵' | '⟶' | '⟷', .. }) {
                    // Keep the long glyph for short labels. For wider labels, use
                    // the corresponding extensible arrow with a thin margin on both sides.
                    let needed = label_width + space_width(6, &self.params, style);
                    if needed > base.width {
                        base = self.stretch_h(base, &needed, style)?;
                    }
                } else if label_width > base.width {
                    base = self.stretch_h(base, &label_width, style)?;
                }
                let mut result = self.stack_limits(base, top, bottom, style);
                // Extensible arrows and annotated relations retain relation spacing.
                if matches!(class, Some(AtomKind::Rel | AtomKind::Bin)) {
                    result.class = class;
                }
                Ok(result)
            }
            MathNode::Accent(base, kind) => self.accent(base, *kind, style),
            MathNode::CancelTo(value, expr) => self.cancelto(value, expr, style),
            MathNode::Matrix(ms, spec, rows) => self.matrix(*ms, spec, rows, style),
            MathNode::Substack(lines) => self.substack(lines, style),
            MathNode::Ref(key) => self.reference(key, style),
            MathNode::Tag { star, body } => self.tag_box(*star, body, style),
            MathNode::Label(_) | MathNode::NoNumber => Ok(Item {
                bx: MathBox::empty(),
                class: None,
            }),
            MathNode::Hline => Err(Error::Unsupported {
                what: "hline outside array".into(),
            }),
            MathNode::Intertext(_n) => Ok(Item {
                class: Some(AtomKind::Ord),
                bx: self.take_box()?,
            }),
            MathNode::Color(c, body) | MathNode::TextColor(c, body) => {
                let inner = self.take_box()?;
                Ok(Item {
                    class: class_of(body, style),
                    bx: color_wrap(*c, inner),
                })
            }
            MathNode::ColorBox(c, _body) => {
                let inner = self.take_box()?;
                let pad = self.params.mu(style) * Dim::from_i64(3);
                Ok(Item {
                    class: Some(AtomKind::Inner),
                    bx: back_color_wrap(*c, pad_box(inner, &pad)),
                })
            }
            MathNode::FColorBox(border, fill, _body) => {
                let inner = self.take_box()?;
                let pad = self.params.mu(style) * Dim::from_i64(3);
                let thick = self.params.fraction_rule_thickness.clone() * self.params.scale(style);
                Ok(Item {
                    class: Some(AtomKind::Inner),
                    bx: back_color_wrap(
                        *fill,
                        frame_wrap(thick, Some(*border), pad_box(inner, &pad)),
                    ),
                })
            }
        }
    }

    fn glyph(&self, ch: char, style: MathStyle) -> Result<MathBox, Error> {
        self.styled_glyph(ch, TextStyle::Rm, style)
    }

    fn styled_glyph(&self, ch: char, text_style: TextStyle, style: MathStyle) -> Result<MathBox, Error> {
        let base = match self.font.glyph(ch) {
            Ok(glyph) => glyph,
            Err(error @ Error::Font(crate::FontError::MissingGlyph { .. })) => {
                let Some(fallback) = self.fallback else { return Err(error); };
                let Some(glyph) = fallback(ch, text_style)? else { return Err(error); };
                if glyph.units_per_em == 0 {
                    return Err(error);
                }
                let s = self.params.scale(style);
                if glyph.outline.is_empty() { return Ok(MathBox::kern(&glyph.advance * &s)); }
                let scale = &s * &Dim::ratio(i64::from(self.font.units_per_em()), i64::from(glyph.units_per_em));
                return Ok(MathBox {
                    width: &glyph.advance * &s, height: &glyph.height * &s, depth: &glyph.depth * &s,
                    italic: Dim::zero(), shift: Dim::zero(),
                    content: BoxContent::Glyph { ch, glyph_id: 0, scale, outline: Some(glyph.outline), embolden: false },
                });
            }
            Err(error) => return Err(error),
        };
        let glyph_id = self
            .font
            .script_alternate_glyph_id(base.glyph_id, style.script_level())
            .unwrap_or(base.glyph_id);

        let g = if glyph_id == base.glyph_id {
            base
        } else {
            self.font.glyph_id(ch, glyph_id)?
        };

        let s = self.params.scale(style);
        let italic = self.font.italic_correction(glyph_id);

        Ok(MathBox {
            width: &g.advance * &s,
            height: &g.height * &s,
            depth: &g.depth * &s,
            italic: &italic * &s,
            shift: Dim::zero(),
            content: BoxContent::glyph(ch, glyph_id, s),
        })
    }

    fn glyph_id(&self, ch: char, gid: u16, style: MathStyle) -> Result<MathBox, Error> {
        let glyph_id = self
            .font
            .script_alternate_glyph_id(gid, style.script_level())
            .unwrap_or(gid);
        let g = self.font.glyph_id(ch, glyph_id)?;
        let s = self.params.scale(style);
        let italic = self.font.italic_correction(glyph_id);

        Ok(MathBox {
            width: &g.advance * &s,
            height: &g.height * &s,
            depth: &g.depth * &s,
            italic: &italic * &s,
            shift: Dim::zero(),
            content: BoxContent::glyph(ch, glyph_id, s),
        })
    }

    fn length(&self, value: &MathLength, style: MathStyle) -> Dim {
        match value {
            MathLength::Em(d) => d * &self.params.em(style),
            MathLength::Ex(d) => d * &self.params.x_height * self.params.scale(style),
            MathLength::Pt(d) => d / &self.root_em_size_pt,
        }
    }

    // Letters with a real bold face have already become styled text runs.
    // Stroke remaining symbols once, even inside nested \bm groups.
    fn math_symbol(&self, ch: char, style: MathStyle) -> Result<MathBox, Error> {
        let mut bx = self.glyph(ch, style)?;
        if self.bold.get() {
            self.embolden_symbol(&mut bx);
        }
        Ok(bx)
    }

    fn embolden_symbol(&self, bx: &mut MathBox) {
        if let BoxContent::Glyph { scale, embolden, .. } = &mut bx.content {
            *embolden = true;
            let pad = super::symbol_bold_padding(scale, &self.root_em_size_pt);
            bx.height = &bx.height + &pad;
            bx.depth = &bx.depth + &pad;
        }
    }

    fn math_group(&self, kind: MathGroup, style: MathStyle) -> Result<Item, Error> {
        if matches!(kind, MathGroup::Normal | MathGroup::Bold) {
            return self.take_item();
        }
        let body = self.take_box()?;
        if let MathGroup::Class(class, _) = kind {
            return Ok(Item { bx: body, class: Some(class) });
        }

        if kind == MathGroup::Clap {
            // Center the ink without widening a limit, even in script styles.
            let offset = -(&body.width / &Dim::from_i64(2));
            let bx = MathBox::hpack(vec![MathBox::kern(offset.clone()), body, MathBox::kern(offset)]);
            return Ok(Item { bx, class: Some(AtomKind::Ord) });
        }

        if matches!(kind, MathGroup::Smash | MathGroup::SmashTop | MathGroup::SmashBottom) {
            // Children retain their real geometry for drawing. Only the wrapper
            // has reduced dimensions for surrounding scripts and delimiters.
            self.has_smash.set(true);
            let mut bx = MathBox::hpack(vec![body]);
            if kind != MathGroup::SmashBottom {
                bx.height = Dim::zero();
            }
            if kind != MathGroup::SmashTop {
                bx.depth = Dim::zero();
            }
            return Ok(Item { bx, class: Some(AtomKind::Ord) });
        }

        // amsmath uses 18mu in displays, 12mu for inline \mod, 8mu for
        // parenthesized annotations. Only the prefix is upright.
        let parens = kind != MathGroup::Mod;
        let before = if style.is_display() { 18 } else if parens { 8 } else { 12 };
        let skip = |units| MathBox::kern(space_width(units, &self.params, style));
        let mut pieces = vec![skip(before)];
        if parens {
            pieces.push(self.glyph('(', style)?);
        }
        if kind != MathGroup::Pod {
            pieces.push(self.text_run("mod", TextStyle::Rm, style)?.bx);
            pieces.push(skip(6));
        }
        pieces.push(body);
        if parens {
            pieces.push(self.glyph(')', style)?);
        }
        let class = if parens { AtomKind::Close } else { AtomKind::Ord };
        Ok(Item { bx: MathBox::hpack(pieces), class: Some(class) })
    }

    fn space_dim(&self, kind: &SpaceKind, style: MathStyle) -> Dim {
        let mu = self.params.mu(style);
        match kind {
            SpaceKind::Thin => mu * Dim::from_i64(3),
            SpaceKind::Medium => mu * Dim::from_i64(4),
            SpaceKind::Thick => mu * Dim::from_i64(5),
            SpaceKind::NegThin => -(mu * Dim::from_i64(3)),
            SpaceKind::Quad => self.params.em(style),
            SpaceKind::Qquad => self.params.em(style) * Dim::from_i64(2),
            SpaceKind::ControlSpace => self.params.em(style) / Dim::from_i64(3),
            SpaceKind::Hspace(d) => d * &self.params.scale(style),
            SpaceKind::Length(len) => self.length(len, style),
        }
    }

    fn text_run(&self, s: &str, ts: TextStyle, style: MathStyle) -> Result<Item, Error> {
        if ts == TextStyle::Pmb {
            return self.pmb(s, style);
        }
        let mut kids = Vec::new();
        for c in s.chars() {
            if c == ' ' {
                kids.push(MathBox::kern(self.params.mu(style) * Dim::from_i64(4)));
            } else {
                kids.push(self.styled_glyph(styled_char(c, ts), ts, style)?);
            }
        }
        Ok(Item {
            bx: MathBox::hpack(kids),
            class: Some(AtomKind::Ord),
        })
    }

    /// Lays out a text run. Inline math boxes come from the planned children,
    /// in document order (see `plan_text`).
    fn text_items(&self, run: &TextRun, ts: TextStyle, style: MathStyle) -> Result<Item, Error> {
        if ts == TextStyle::Pmb {
            return self.pmb(&run.to_plain_string(), style);
        }

        let mut kids = Vec::new();
        let mut stack = vec![(run.items().iter(), ts)];

        while let Some((mut iter, cur_style)) = stack.pop() {
            while let Some(item) = iter.next() {
                match item {
                    TextItem::Str(s) => {
                        for c in s.chars() {
                            kids.push(self.styled_glyph(styled_char(c, cur_style), cur_style, style)?);
                        }
                    }
                    TextItem::Space | TextItem::ControlSpace | TextItem::NoBreakSpace => {
                        kids.push(MathBox::kern(self.params.mu(style) * Dim::from_i64(4)));
                    }
                    TextItem::Symbol(s) => match *s {
                        "ldots" => {
                            kids.push(self.glyph(styled_char('\u{2026}', cur_style), style)?);
                        }
                        name => {
                            let units = match name {
                                "thinspace" => 3,
                                "medspace" => 4,
                                "thickspace" => 5,
                                "negthinspace" => -3,
                                "negmedspace" => -4,
                                "negthickspace" => -5,
                                "enspace" => 9,
                                "quad" => 18,
                                "qquad" => 36,
                                _ => 4,
                            };
                            kids.push(MathBox::kern(self.params.mu(style) * Dim::from_i64(units)));
                        }
                    },
                    TextItem::Nested(st, r) => {
                        stack.push((iter, cur_style));
                        // Bold and italic text declarations change independent
                        // font attributes. A normal run resets both.
                        let nested_style = match (cur_style, *st) {
                            (TextStyle::It | TextStyle::Boldsymbol, TextStyle::Bf)
                            | (TextStyle::Bf | TextStyle::Boldsymbol, TextStyle::It) => TextStyle::Boldsymbol,
                            _ => *st,
                        };
                        stack.push((r.items().iter(), nested_style));
                        break;
                    }
                    TextItem::Math(_) => {
                        kids.push(self.take_box()?);
                    }
                }
            }
        }

        Ok(Item {
            bx: MathBox::hpack(kids),
            class: Some(AtomKind::Ord),
        })
    }

    fn pmb(&self, s: &str, style: MathStyle) -> Result<Item, Error> {
        let base = self.text_run(s, TextStyle::Rm, style)?;
        let dx = self.params.em(style) / Dim::from_i64(25);
        let shifted = MathBox::hpack(vec![MathBox::kern(dx.clone()), base.bx.clone()]);
        Ok(Item {
            class: Some(AtomKind::Ord),
            bx: MathBox {
                width: &base.bx.width + &dx,
                height: base.bx.height.clone(),
                depth: base.bx.depth.clone(),
                italic: Dim::zero(),
                shift: Dim::zero(),
                content: BoxContent::Overlap(vec![base.bx, shifted]),
            },
        })
    }

    fn builtin_operator(
        &self,
        name: &str,
        placement: LimitPlacement,
        lower: Option<&MathNode>,
        upper: Option<&MathNode>,
        style: MathStyle,
    ) -> Result<Item, Error> {
        self.operator(
            OperatorSpec {
                name,
                custom: false,
                placement,
                bold: self.bold.get(),
            },
            lower,
            upper,
            style,
        )
    }

    // amsmath joins two upright words with a thin math space. A literal
    // \operatorname{liminf} must still use the exact user-supplied name.
    fn operator_name(&self, spec: OperatorSpec<'_>, style: MathStyle) -> Result<MathBox, Error> {
        let face = if spec.bold { TextStyle::Bf } else { TextStyle::Rm };
        let pair = match (spec.custom, spec.name) {
            (false, "injlim") => ("inj", "lim"),
            (false, "projlim") => ("proj", "lim"),
            (false, "liminf") => ("lim", "inf"),
            (false, "limsup") => ("lim", "sup"),
            (false, "argmax") => ("arg", "max"),
            (false, "argmin") => ("arg", "min"),
            _ => return Ok(self.text_run(spec.name, face, style)?.bx),
        };
        Ok(MathBox::hpack(vec![
            self.text_run(pair.0, face, style)?.bx,
            MathBox::kern(self.space_dim(&SpaceKind::Thin, style)),
            self.text_run(pair.1, face, style)?.bx,
        ]))
    }

    // Keep the dotted integral a single operator: stacked limits center on
    // the whole group and side scripts use the last integral's italic correction.
    fn dotted_integral(&self, integral: MathBox, style: MathStyle) -> Result<MathBox, Error> {
        let dots = if style.is_display() {
            self.glyph('⋯', style)?
        } else {
            let dot = self.glyph('⋅', style)?;
            let gap = if style.script_level() == 0 { Dim::ratio(3, 2) } else { Dim::one() };
            let kern = MathBox::kern(self.params.mu(style) * gap);
            MathBox::hpack(vec![dot.clone(), kern.clone(), dot.clone(), kern, dot])
        };
        let italic = integral.italic.clone();
        let mut bx = MathBox::hpack(vec![integral.clone(), dots, integral]);
        bx.italic = italic;
        Ok(bx)
    }

    fn operator(
        &self,
        spec: OperatorSpec<'_>,
        lower: Option<&MathNode>,
        upper: Option<&MathNode>,
        style: MathStyle,
    ) -> Result<Item, Error> {
        let stacked = match spec.placement {
            LimitPlacement::Display => style.is_display(),
            LimitPlacement::AboveBelow => true,
            LimitPlacement::Side => false,
        };
        let glyph = if spec.custom {
            None
        } else {
            operator_glyph(spec.name)
        };
        let mut op = match glyph {
            Some(ch) => {
                let min_height = if style.is_display() {
                    self.params.display_operator_min_height.clone() * self.params.scale(style)
                } else {
                    Dim::zero()
                };
                let mut operator = self.sized_glyph(ch, &min_height, style)?;
                if spec.bold {
                    self.embolden_symbol(&mut operator);
                }
                if spec.name == "idotsint" {
                    self.dotted_integral(operator, style)?
                } else {
                    operator
                }
            }
            None => self.operator_name(spec, style)?,
        };
        if glyph.is_some() {
            let axis = &self.params.axis_height * &self.params.scale(style);
            op.shift = &axis - &((&op.height - &op.depth) / &Dim::from_i64(2));
        }
        if lower.is_none() && upper.is_none() {
            if !op.shift.is_zero() {
                op = shifted_hpack(vec![op]);
            }
            return Ok(Item {
                bx: op,
                class: Some(AtomKind::Op),
            });
        }
        if stacked {
            return self.attach_large_op_limits(op, upper, lower, style);
        }
        if glyph.is_some() {
            return self.attach_large_op_scripts(op, lower, upper, style);
        }
        self.attach_scripts_to_box(op, Some(AtomKind::Op), lower, upper, style)
    }

    fn row(&self, items: &[MathNode], style: MathStyle) -> Result<Item, Error> {
        let mut laid = Vec::with_capacity(items.len());
        for (node, local_style) in styled_atoms(items, style) {
            laid.push((node, local_style, self.take_item()?));
        }
        // A skip adds to the glue between atoms. It does not turn a binary
        // operator into a unary one. Look past runs of skips in one linear pass.
        let mut next = laid.iter().filter_map(|(_, _, item)| item.class).skip(1);
        let mut prev = None;
        let mut classes = Vec::with_capacity(laid.len());
        for (_, _, item) in &laid {
            classes.push(item.class.map(|c| {
                let class = convert_bin(prev, c, next.next());
                prev = Some(class);
                class
            }));
        }
        let class = match classes.as_slice() {
            [only] => *only,
            _ => Some(AtomKind::Ord),
        };
        let mut out = Vec::new();
        let mut previous = None;
        let mut after_bmod = false;
        for ((node, local_style, item), current) in laid.into_iter().zip(classes) {
            let bmod = matches!(node, MathNode::Bmod);
            if let (Some(left), Some(right)) = (previous, current) {
                // Unlike ordinary binary glue, \bmod keeps 5mu on each side in scripts.
                let mu = if bmod || after_bmod { 5 } else { atom_space_mu(left, right, local_style) };
                let width = space_width(mu, &self.params, local_style);
                if !width.is_zero() {
                    out.push(MathBox::kern(width));
                }
            }
            if current.is_some() {
                previous = current;
                after_bmod = bmod;
            }
            let italic = (row_needs_math_italic_kern(node) && !item.bx.italic.is_zero())
                .then(|| item.bx.italic.clone());
            out.push(item.bx);
            if let Some(kern) = italic {
                out.push(MathBox::kern(kern));
            }
        }
        Ok(Item {
            bx: MathBox::hpack(out),
            class,
        })
    }

    fn fraction(
        &self,
        kind: FracStyle,
        style: MathStyle,
        thickness: Option<Dim>,
    ) -> Result<Item, Error> {
        let mut num = self.take_box()?;
        let den = self.take_box()?;
        let s = self.params.scale(style);
        let thick = thickness.unwrap_or_else(|| &self.params.fraction_rule_thickness * &s);
        if matches!(kind, FracStyle::Cfrac | FracStyle::CfracLeft | FracStyle::CfracRight) {
            // amsmath inserts a strut in the numerator of each continued fraction.
            let strut = Self::amsmath_strut(&self.tex_points_in_root_em(TEX_BASELINE_SKIP_PT));
            num.height = num.height.max(&strut.height);
            num.depth = num.depth.max(&strut.depth);
        }
        let alignment = match kind {
            FracStyle::CfracLeft => ColSpec::Left,
            FracStyle::CfracRight => ColSpec::Right,
            _ => ColSpec::Center,
        };
        let width = num.width.max(&den.width);
        let num = align_in(num, &width, alignment);
        let den = center_in(den, &width);
        let mut parts = Vec::with_capacity(3);
        let (rise, drop) = if thick.is_zero() {
            // A stack has its own baseline shifts. Split any additional
            // clearance equally instead of leaving space for a phantom rule.
            let (up, down, gap) = if style.is_display() {
                (
                    &self.params.stack_top_display_style_shift_up,
                    &self.params.stack_bottom_display_style_shift_down,
                    &self.params.stack_display_style_gap_min,
                )
            } else {
                (
                    &self.params.stack_top_shift_up,
                    &self.params.stack_bottom_shift_down,
                    &self.params.stack_gap_min,
                )
            };
            let up = up * &s;
            let down = down * &s;
            let clearance = &up + &down - &num.depth - &den.height;
            let extra = (gap * &s - clearance).clamp_nonneg() / Dim::from_i64(2);
            (up + &extra, down + extra)
        } else {
            let axis = &self.params.axis_height * &s;
            let half = &thick / &Dim::from_i64(2);
            let (up, down, gap_num, gap_den) = if style.is_display() {
                (
                    &self.params.fraction_numerator_display_style_shift_up,
                    &self.params.fraction_denominator_display_style_shift_down,
                    &self.params.fraction_num_display_style_gap_min,
                    &self.params.fraction_denom_display_style_gap_min,
                )
            } else {
                (
                    &self.params.fraction_numerator_shift_up,
                    &self.params.fraction_denominator_shift_down,
                    &self.params.fraction_numerator_gap_min,
                    &self.params.fraction_denominator_gap_min,
                )
            };
            let rise = (up * &s).max(&(&axis + &half + gap_num * &s + &num.depth));
            let drop = (down * &s).max(&(&den.height + gap_den * &s + &half - &axis).clamp_nonneg());
            parts.push(MathBox::rule(width.clone(), thick, Dim::zero()).with_shift(&axis - &half));
            (rise, drop)
        };
        let height = &rise + &num.height;
        let depth = &drop + &den.depth;
        parts.insert(0, num.with_shift(rise));
        parts.push(den.with_shift(-drop));
        Ok(Item {
            class: Some(AtomKind::Inner),
            bx: MathBox {
                width,
                height,
                depth,
                italic: Dim::zero(),
                shift: Dim::zero(),
                content: BoxContent::Overlap(parts),
            },
        })
    }

    fn radical(
        &self,
        deg: Option<&MathNode>,
        _rad: &MathNode,
        style: MathStyle,
    ) -> Result<Item, Error> {
        let rad_b = self.take_box()?;
        let s = self.params.scale(style);
        let thick = &self.params.radical_rule_thickness * &s;
        let extra = &self.params.radical_extra_ascender * &s;
        let gap = if style.is_display() {
            &self.params.radical_display_style_vertical_gap * &s
        } else {
            &self.params.radical_vertical_gap * &s
        };
        // RadicalExtraAscender reserves whitespace above the
        // finished radical; it is not part of the minimum span passed to MathVariants.
        let needed = &rad_b.height + &rad_b.depth + &gap + &thick;
        let mut surd = self.sized_glyph('√', &needed, style)?;
        let surd_span = &surd.height + &surd.depth;
        let radicand_span = &rad_b.height + &rad_b.depth;

        // A ready-made radical variant can be taller
        // than the minimum request. Redistribute that discrete slack into
        // the vertical gap instead of lowering the entire surd to the
        // original rule position.
        let distributed_gap =
            (&(&(&surd_span - &thick) - &radicand_span) + &gap) / &Dim::from_i64(2);
        let gap = gap.max(&distributed_gap);
        let inner_ascent = &rad_b.height + &gap + &thick;
        let surd_descent = (&surd_span - &inner_ascent).clamp_nonneg();
        surd.shift = &inner_ascent - &surd.height;

        let bar = MathBox::rule(rad_b.width.clone(), thick.clone(), Dim::zero())
            .with_shift(&rad_b.height + &gap);
        let mut height = &inner_ascent + &extra;
        let mut depth = rad_b.depth.max(&surd_descent);
        let rad_col = MathBox {
            width: rad_b.width.clone(),
            height: height.clone(),
            depth: rad_b.depth.clone(),
            italic: Dim::zero(),
            shift: Dim::zero(),
            content: BoxContent::Overlap(vec![bar, rad_b]),
        };
        let mut width = &surd.width + &rad_col.width;
        let mut kids = Vec::with_capacity(if deg.is_some() { 5 } else { 2 });
        if deg.is_some() {
            let db = self.take_box()?;
            // A narrow index must not pull the surd past the start of the index.
            let before = (&self.params.radical_kern_before_degree * &s).clamp_nonneg();
            let after = (&self.params.radical_kern_after_degree * &s).max(&(-db.width.clone()));
            let pct = Dim::ratio(i64::from(self.params.radical_degree_bottom_raise_percent), 100);
            // Keep one stroke of clearance above the hook. On STIX's short
            // surds, the nominal degree position intersects the hook itself.
            let raise = &surd_span * &pct - &surd_descent + &db.depth + &thick;
            height = height.max(&(&db.height + &raise));
            depth = depth.max(&(&db.depth - &raise).clamp_nonneg());
            width = width + &before + &db.width + &after;
            kids.push(MathBox::kern(before));
            kids.push(db.with_shift(raise));
            kids.push(MathBox::kern(after));
        }
        kids.push(surd);
        kids.push(rad_col);
        Ok(Item {
            class: Some(AtomKind::Inner),
            bx: MathBox {
                width,
                height,
                depth,
                italic: Dim::zero(),
                shift: Dim::zero(),
                content: BoxContent::HList(kids),
            },
        })
    }

    fn scripts(
        &self,
        base: &MathNode,
        sub: Option<&MathNode>,
        sup: Option<&MathNode>,
        style: MathStyle,
    ) -> Result<Item, Error> {
        let base = selected(base, style);
        let mut nucleus = base;
        while let MathNode::Group(MathGroup::Bold, body) = nucleus {
            nucleus = body;
        }
        if let Some(mut op) = base.bare_operator() {
            op.bold |= self.bold.get();
            // A grouped sum such as \bm{\sum}_i carries its scripts outside
            // the nucleus. Explicit modifiers use ConfiguredOperator instead.
            if matches!(nucleus, MathNode::Sum(None, None)) {
                op.placement = sum_placement(sub, sup, style);
            }
            return self.operator(op, sub, sup, style);
        }
        let base_it = self.take_item()?;
        if let MathNode::Group(MathGroup::Class(AtomKind::Op, mode), _) = nucleus {
            if *mode == LimitPlacement::AboveBelow
                || (*mode == LimitPlacement::Display && style.is_display())
            {
                return self.attach_large_op_limits(base_it.bx, sup, sub, style);
            }
        }
        self.attach_scripts_to_box(base_it.bx, base_it.class, sub, sup, style)
    }

    fn attach_scripts_to_box(
        &self,
        base: MathBox,
        class: Option<AtomKind>,
        sub: Option<&MathNode>,
        sup: Option<&MathNode>,
        style: MathStyle,
    ) -> Result<Item, Error> {
        if sub.is_none() && sup.is_none() {
            return Ok(Item { bx: base, class });
        }
        let s = self.params.scale(style);
        let simple_character_nucleus = matches!(&base.content, BoxContent::Glyph { .. });
        let after = &self.params.space_after_script * &self.params.scale(style);
        let mut sup_shift = Dim::zero();
        let mut sub_shift = Dim::zero();
        let sup_laid = if let Some(_e) = sup {
            sup_shift = if style.is_cramped() {
                &self.params.superscript_shift_up_cramped * &s
            } else {
                &self.params.superscript_shift_up * &s
            };
            Some(self.take_box()?)
        } else {
            None
        };
        let sub_laid = if let Some(_u) = sub {
            sub_shift = &self.params.subscript_shift_down * &s;
            Some(self.take_box()?)
        } else {
            None
        };
        if simple_character_nucleus {
            if let Some(sp) = &sup_laid {
                let min_bottom = &self.script_placement.superscript_bottom_min * &s;
                sup_shift = sup_shift.max(&(&sp.depth + &min_bottom));
            }

            if let Some(sb) = &sub_laid {
                let max_top = &self.script_placement.subscript_top_max * &s;
                sub_shift = sub_shift.max(&(&sb.height - &max_top).clamp_nonneg());
            }
        }

        self.enforce_paired_script_constraints(
            sup_laid.as_ref(),
            sub_laid.as_ref(),
            &s,
            simple_character_nucleus,
            &mut sup_shift,
            &mut sub_shift,
        );

        let mut kids = vec![base.clone()];
        let mut width = base.width.clone();
        if sup_laid.is_some() && !base.italic.is_zero() {
            kids.push(MathBox::kern(base.italic.clone()));
            width = &width + &base.italic;
        }
        let mut slot_w = Dim::zero();
        let mut slot_h = Dim::zero();
        let mut slot_d = Dim::zero();
        let mut slot_kids = Vec::new();
        if let Some(sp) = sup_laid {
            slot_w = slot_w.max(&sp.width);
            slot_h = slot_h.max(&(&sp.height + &sup_shift));
            slot_d = slot_d.max(&(&sp.depth - &sup_shift).clamp_nonneg());
            slot_kids.push(sp.with_shift(sup_shift));
        }
        if let Some(sb) = sub_laid {
            slot_w = slot_w.max(&sb.width);
            slot_h = slot_h.max(&(&sb.height - &sub_shift).clamp_nonneg());
            slot_d = slot_d.max(&(&sb.depth + &sub_shift));
            slot_kids.push(sb.with_shift(-sub_shift));
        }
        kids.push(MathBox {
            width: slot_w.clone(),
            height: slot_h.clone(),
            depth: slot_d.clone(),
            italic: Dim::zero(),
            shift: Dim::zero(),
            content: BoxContent::Overlap(slot_kids),
        });
        if !after.is_zero() {
            kids.push(MathBox::kern(after.clone()));
        }
        width = &width + &slot_w + &after;
        Ok(Item {
            class,
            bx: MathBox {
                width,
                height: base.height.max(&slot_h),
                depth: base.depth.max(&slot_d),
                italic: Dim::zero(),
                shift: Dim::zero(),
                content: BoxContent::HList(kids),
            },
        })
    }

    fn enforce_paired_script_constraints(
        &self,
        sup: Option<&MathBox>,
        sub: Option<&MathBox>,
        scale: &Dim,
        simple_character_nucleus: bool,
        sup_shift: &mut Dim,
        sub_shift: &mut Dim,
    ) {
        let (Some(sp), Some(sb)) = (sup, sub) else {
            return;
        };

        let gap = &*sup_shift + &*sub_shift - &sp.depth - &sb.height;
        let min_gap = &self.params.sub_superscript_gap_min * scale;

        if matches!(gap.cmp(&min_gap), Some(Ordering::Less)) {
            *sub_shift = &*sub_shift + (&min_gap - &gap);
        }

        if simple_character_nucleus {
            let current_bottom = &*sup_shift - &sp.depth;
            let target_bottom =
                &self.script_placement.superscript_bottom_max_with_subscript * scale;

            if matches!(current_bottom.cmp(&target_bottom), Some(Ordering::Less)) {
                let raise = &target_bottom - &current_bottom;
                let lowered_subscript = &*sub_shift - &raise;

                if !matches!(
                    lowered_subscript.cmp(&Dim::zero()),
                    Some(Ordering::Less) | None
                ) {
                    *sup_shift = &*sup_shift + &raise;
                    *sub_shift = lowered_subscript;
                }
            }
        }
    }
    fn delimited(
        &self,
        open: &Delimiter,
        body_b: MathBox,
        close: &Delimiter,
        style: MathStyle,
    ) -> Result<Item, Error> {
        let axis = &self.params.axis_height * &self.params.scale(style);
        let needed = self.delimiter_target(&body_b.height, &body_b.depth, &axis);
        let left = self.center_delimiter(self.delim_box(open, &needed, style)?, &axis);
        let right = self.center_delimiter(self.delim_box(close, &needed, style)?, &axis);
        Ok(Item {
            class: Some(AtomKind::Inner),
            bx: shifted_hpack(vec![left, body_b, right]),
        })
    }

    fn delimited_parts(
        &self,
        open: &Delimiter,
        items: &[MathNode],
        close: &Delimiter,
        style: MathStyle,
    ) -> Result<Item, Error> {
        let axis = &self.params.axis_height * &self.params.scale(style);
        // All non-delimiter children have already been laid out exactly once.
        // Measure them together before choosing any of the three delimiters.
        let mut height = Dim::zero();
        let mut depth = Dim::zero();
        for item in self.kids.borrow().iter() {
            height = height.max(&item.bx.height);
            depth = depth.max(&item.bx.depth);
        }
        let needed = self.delimiter_target(&height, &depth, &axis);
        let left = self.center_delimiter(self.delim_box(open, &needed, style)?, &axis);
        let right = self.center_delimiter(self.delim_box(close, &needed, style)?, &axis);
        let span = needed.max(&(&left.height + &left.depth)).max(&(&right.height + &right.depth));
        let mut row = Vec::with_capacity(items.len() + 2);
        row.push(left);
        for item in items {
            row.push(if let MathNode::Middle(d) = item {
                self.center_delimiter(self.delim_box(d, &span, style)?, &axis)
            } else {
                self.take_box()?
            });
        }
        row.push(right);
        Ok(Item { class: Some(AtomKind::Inner), bx: shifted_hpack(row) })
    }

    fn delimiter_target(&self, height: &Dim, depth: &Dim, axis: &Dim) -> Dim {
        let above = (height - axis).clamp_nonneg();
        let below = depth + axis;
        let max_distance = above.max(&below);
        let factor_target =
            &max_distance * &Dim::ratio(TEX_DELIMITER_FACTOR_NUM, TEX_DELIMITER_FACTOR_DEN);
        let shortfall_target =
            (&(&max_distance * &Dim::from_i64(2)) - &self.delimiter_shortfall).clamp_nonneg();
        factor_target.max(&shortfall_target)
    }

    fn center_delimiter(&self, mut bx: MathBox, axis: &Dim) -> MathBox {
        if matches!(bx.content, BoxContent::Empty) {
            return bx;
        }
        let center = &(&bx.height - &bx.depth) / &Dim::from_i64(2);
        bx.shift = axis - &center;
        bx
    }

    fn explicit_delim_span(&self, size: DelimSize, style: MathStyle) -> Dim {
        let em = self.params.em(style);
        let n = match size {
            DelimSize::Big => 12,
            DelimSize::Big2 => 18,
            DelimSize::Bigg => 24,
            DelimSize::Bigg2 => 30,
        };
        em * Dim::from_i64(n) / Dim::from_i64(10)
    }

    fn delim_box(&self, d: &Delimiter, needed: &Dim, style: MathStyle) -> Result<MathBox, Error> {
        match d {
            Delimiter::Empty => Ok(MathBox::empty()),
            Delimiter::Char('<') => self.sized_glyph('⟨', needed, style),
            Delimiter::Char('>') => self.sized_glyph('⟩', needed, style),
            Delimiter::Char(c) => self.sized_glyph(*c, needed, style),
            Delimiter::Named(n) => {
                let ch = named_delim(n)?;
                self.sized_glyph(ch, needed, style)
            }
        }
    }

    fn sized_glyph(&self, ch: char, needed: &Dim, style: MathStyle) -> Result<MathBox, Error> {
        let base = self.font.glyph(ch)?;
        let mut best = self.glyph(ch, style)?;
        let mut best_span = &best.height + &best.depth;
        for gid in self.font.vertical_variants(base.glyph_id) {
            let cand = self.glyph_id(ch, gid, style)?;
            let span = &cand.height + &cand.depth;
            let meets = span.cmp(needed).is_some_and(|o| o != Ordering::Less);
            let best_short = best_span.cmp(needed).is_some_and(|o| o == Ordering::Less);
            let tighter = span.cmp(&best_span).is_some_and(|o| o == Ordering::Less);
            let taller = span.cmp(&best_span).is_some_and(|o| o == Ordering::Greater);
            if (meets && (best_short || tighter)) || (best_short && taller) {
                best_span = span;
                best = cand;
            }
        }
        // STIX supplies no taller variants of these straight bars. Keep
        // the advance and math-axis alignment without tiling glyphs.
        if matches!(ch, '|' | '‖') && best_span.cmp(needed) == Some(Ordering::Less) {
            let scale = self.params.scale(style);
            let axis = &self.params.axis_height * &scale;
            let half = needed / &Dim::from_i64(2);
            let stroke = &self.params.fraction_rule_thickness * &scale;
            let bar = MathBox::rule(stroke, &half + &axis, &half - &axis);
            if ch == '|' {
                return Ok(center_in(bar, &best.width));
            }
            let gap = MathBox::kern(self.params.mu(style) * Dim::from_i64(2));
            return Ok(center_in(MathBox::hpack(vec![bar.clone(), gap, bar]), &best.width));
        }
        Ok(best)
    }

    fn stretch_h(&self, base: MathBox, needed: &Dim, style: MathStyle) -> Result<MathBox, Error> {
        let BoxContent::Glyph { ch, glyph_id, outline: None, .. } = base.content else {
            return Ok(base);
        };
        let mut best = base;
        let mut best_w = best.width.clone();
        for gid in self.font.horizontal_variants(glyph_id) {
            let cand = self.glyph_id(ch, gid, style)?;
            let wider_needed = best_w.cmp(needed).is_some_and(|o| o == Ordering::Less);
            let fits = cand.width.cmp(needed).is_some_and(|o| o != Ordering::Less);
            let tighter = cand.width.cmp(&best_w).is_some_and(|o| o == Ordering::Less);
            let longer = cand
                .width
                .cmp(&best_w)
                .is_some_and(|o| o == Ordering::Greater);
            if (fits && (wider_needed || tighter)) || (wider_needed && longer) {
                best_w = cand.width.clone();
                best = cand;
            }
        }
        if best_w.cmp(needed).is_some_and(|o| o != Ordering::Less) {
            return Ok(best);
        }
        if let Some(asm) = self.assemble_h(ch, glyph_id, needed, style) {
            if asm
                .width
                .cmp(&best_w)
                .is_some_and(|o| o == Ordering::Greater)
            {
                return Ok(asm);
            }
        }
        Ok(best)
    }

    fn assemble_h(&self, ch: char, gid: u16, needed: &Dim, style: MathStyle) -> Option<MathBox> {
        let mut parts = self.font.horizontal_assembly_parts(gid);
        if parts.is_empty() {
            // STIX has assemblies on the base arrows, not the long glyphs
            // or their script alternates. Resolve the recipe before scaling.
            let seed = match ch {
                '⟵' => '←',
                '⟶' => '→',
                '⟷' => '↔',
                '←' | '→' | '↔' | '⏞' | '⏟' => ch,
                _ => return None,
            };
            let original = self.font.glyph(seed).ok()?.glyph_id;
            if original == gid {
                return None;
            }
            parts = self.font.horizontal_assembly_parts(original);
            if parts.is_empty() {
                return None;
            }
        }
        let s = self.params.scale(style);
        let fu = |n: u16| Dim::from_font_units(i64::from(n), self.params.units_per_em) * &s;
        // The straight shafts in STIX arrows and braces can be drawn once
        // per span. Keep the real heads and cusp, even when a label would
        // exceed the generic assembly's bounded number of repeated parts.
        let straight = match (ch, parts.as_slice()) {
            ('←' | '⟵', [(l, _, _, _, false), (m, _, _, _, true)]) => {
                Some((Some(*l), *m, None, None))
            }
            ('→' | '⟶', [(m, _, _, _, true), (r, _, _, _, false)]) => {
                Some((None, *m, None, Some(*r)))
            }
            ('↔' | '⟷', [(l, _, _, _, false), (m, _, _, _, true), (r, _, _, _, false)]) => {
                Some((Some(*l), *m, None, Some(*r)))
            }
            ('⏞' | '⏟', [
                (l, _, _, _, false), (a, _, _, _, true), (c, _, _, _, false),
                (b, _, _, _, true), (r, _, _, _, false),
            ]) if a == b => Some((Some(*l), *a, Some(*c), Some(*r))),
            _ => None,
        };
        if let Some((left, shaft, center, right)) = straight {
            let (bottom, top) = self.font.vertical_ink_bounds(shaft);
            let thickness = Dim::from_font_units(top - bottom, self.params.units_per_em) * &s;
            let bottom = Dim::from_font_units(bottom, self.params.units_per_em) * &s;
            // Overlap the straight part of each glyph by one stroke width to
            // avoid raster seams. A tail without a head keeps a 1mu bearing.
            let end = |head| match head {
                Some(id) => self.glyph_id(ch, id, style).ok(),
                None => Some(MathBox::kern(self.params.mu(style) + &thickness)),
            };
            let left = end(left)?;
            let right = end(right)?;
            let remainder = needed - &left.width - &right.width;
            let center = center.map(|id| self.glyph_id(ch, id, style)).transpose().ok()?;
            let span = match &center {
                Some(cusp) => (remainder - &cusp.width) / Dim::from_i64(2),
                None => remainder,
            };
            let width = span + &thickness + &thickness;
            if width > Dim::zero() && thickness > Dim::zero() {
                let kern = MathBox::kern(-thickness.clone());
                let bar = MathBox::rule(width, thickness, Dim::zero()).with_shift(bottom);
                let mut kids = Vec::with_capacity(if center.is_some() { 9 } else { 5 });
                kids.push(left);
                if let Some(cusp) = center {
                    kids.extend([kern.clone(), bar.clone(), kern.clone(), cusp]);
                }
                kids.extend([kern.clone(), bar, kern, right]);
                return Some(shifted_hpack(kids));
            }
        }
        let sequence = |copies: u32| {
            let mut v = Vec::new();
            for &(id, start, end, adv, ext) in &parts {
                if ext {
                    for _ in 0..copies {
                        v.push((id, start, end, adv));
                    }
                } else {
                    v.push((id, start, end, adv));
                }
            }
            v
        };
        let width_of = |seq: &[(u16, u16, u16, u16)]| {
            if seq.is_empty() {
                return Dim::zero();
            }
            let mut w = fu(seq[0].3);
            for i in 1..seq.len() {
                let overlap = seq[i - 1].2.min(seq[i].1);
                w = &w + &fu(seq[i].3) - &fu(overlap);
            }
            w
        };
        let mut copies = 0u32;
        while copies < 64 {
            if width_of(&sequence(copies))
                .cmp(needed)
                .is_some_and(|o| o != Ordering::Less)
            {
                break;
            }
            copies += 1;
        }
        let seq = sequence(copies);
        if seq.is_empty() {
            return None;
        }
        let mut kids = Vec::new();
        for (i, &(id, start, _, _)) in seq.iter().enumerate() {
            if i > 0 {
                let overlap = seq[i - 1].2.min(start);
                kids.push(MathBox::kern(-(fu(overlap))));
            }
            kids.push(self.glyph_id(ch, id, style).ok()?);
        }
        Some(MathBox::hpack(kids))
    }

    fn attach_large_op_scripts(
        &self,
        op: MathBox,
        sub: Option<&MathNode>,
        sup: Option<&MathNode>,
        style: MathStyle,
    ) -> Result<Item, Error> {
        let scale = self.params.scale(style);

        let sup_laid = match sup {
            Some(_) => Some(self.take_box()?),
            None => None,
        };
        let sub_laid = match sub {
            Some(_) => Some(self.take_box()?),
            None => None,
        };

        // The glyph already sits on the math axis. Apply its italic
        // correction to the upper branch and remove it from the common width.
        let base_height = (&op.height + &op.shift).clamp_nonneg();
        let base_depth = (&op.depth - &op.shift).clamp_nonneg();

        let mut sup_shift = sup_laid.as_ref().map_or_else(Dim::zero, |sup_box| {
            let standard = if style.is_cramped() {
                &self.params.superscript_shift_up_cramped * &scale
            } else {
                &self.params.superscript_shift_up * &scale
            };
            let from_base =
                &base_height - &(&self.script_placement.superscript_baseline_drop_max * &scale);
            let from_bottom =
                &sup_box.depth + &(&self.script_placement.superscript_bottom_min * &scale);

            standard.max(&from_base).max(&from_bottom)
        });

        let mut sub_shift = sub_laid.as_ref().map_or_else(Dim::zero, |sub_box| {
            let standard = &self.params.subscript_shift_down * &scale;
            let from_base =
                &base_depth + &(&self.script_placement.subscript_baseline_drop_min * &scale);
            let from_top = (&sub_box.height - &(&self.script_placement.subscript_top_max * &scale))
                .clamp_nonneg();

            standard.max(&from_base).max(&from_top)
        });

        self.enforce_paired_script_constraints(
            sup_laid.as_ref(),
            sub_laid.as_ref(),
            &scale,
            true,
            &mut sup_shift,
            &mut sub_shift,
        );

        let italic = op.italic.clone();
        // The negative kern before the script slot moves the lower branch
        // left. Reserve the same amount inside the slot even for a narrow
        // subscript, so the operator's top-right stroke stays in the SVG.
        let mut slot_width = italic.clamp_nonneg();
        let mut slot_height = Dim::zero();
        let mut slot_depth = Dim::zero();
        let mut slot_children = Vec::new();

        if let Some(sup_box) = sup_laid {
            let mut branch = sup_box.with_shift(sup_shift);

            if !italic.is_zero() {
                let vertical_shift = branch.shift.clone();
                branch.shift = Dim::zero();
                branch = MathBox::hpack(vec![MathBox::kern(italic.clone()), branch]);
                branch.shift = vertical_shift;
            }

            slot_width = slot_width.max(&branch.width);
            slot_height = slot_height.max(&(&branch.height + &branch.shift).clamp_nonneg());
            slot_depth = slot_depth.max(&(&branch.depth - &branch.shift).clamp_nonneg());
            slot_children.push(branch);
        }

        if let Some(sub_box) = sub_laid {
            let branch = sub_box.with_shift(-sub_shift);

            slot_width = slot_width.max(&branch.width);
            slot_height = slot_height.max(&(&branch.height + &branch.shift).clamp_nonneg());
            slot_depth = slot_depth.max(&(&branch.depth - &branch.shift).clamp_nonneg());
            slot_children.push(branch);
        }

        let slot = MathBox {
            width: slot_width,
            height: slot_height,
            depth: slot_depth,
            italic: Dim::zero(),
            shift: Dim::zero(),
            content: BoxContent::Overlap(slot_children),
        };

        let after = &self.params.space_after_script * &scale;

        let mut children = vec![op];

        if !italic.is_zero() {
            children.push(MathBox::kern(-italic));
        }

        children.push(slot);

        if !after.is_zero() {
            children.push(MathBox::kern(after));
        }

        Ok(Item {
            class: Some(AtomKind::Op),
            bx: shifted_hpack(children),
        })
    }
    fn attach_large_op_limits(
        &self,
        op: MathBox,
        over: Option<&MathNode>,
        under: Option<&MathNode>,
        style: MathStyle,
    ) -> Result<Item, Error> {
        let over_b = over.map(|_| self.take_box()).transpose()?;
        let under_b = under.map(|_| self.take_box()).transpose()?;
        Ok(self.stack_limits(op, over_b, under_b, style))
    }

    fn stack_limits(
        &self,
        op: MathBox,
        over_b: Option<MathBox>,
        under_b: Option<MathBox>,
        style: MathStyle,
    ) -> Item {
        let s = self.params.scale(style);
        let op_shift = op.shift.clone();
        let op_h = (&op.height + &op_shift).clamp_nonneg();
        let op_d = (&op.depth - &op_shift).clamp_nonneg();

        // TeX shifts stacked limits by half the nucleus italic correction
        // in opposite directions. Include this overhang in the SVG bounds.
        let italic = op.italic.abs();
        let slant = &op.italic / &Dim::from_i64(2);
        let mut width = op.width.clone();
        if let Some(ref o) = over_b {
            width = width.max(&(&o.width + &italic));
        }
        if let Some(ref u) = under_b {
            width = width.max(&(&u.width + &italic));
        }

        let mut height = op_h.clone();
        let mut depth = op_d.clone();

        let mut centered_op = center_in(op.with_shift(Dim::zero()), &width);
        centered_op.shift = op_shift;
        let mut kids = vec![centered_op];

        if let Some(ob) = over_b {
            let gap = self.params.upper_limit_gap_min.clone() * &s;
            let rise = self.params.upper_limit_baseline_rise_min.clone() * &s;

            // Baseline-rise and edge-gap minima
            // are independent constraints. Limit depth participates only
            // in the edge-gap inequality.
            let offset = rise.max(&(&gap + &ob.depth));
            let sh = &op_h + &offset;

            height = height.max(&(&sh + &ob.height));
            let x = &((&width - &ob.width) / &Dim::from_i64(2)) + &slant;
            kids.push(shift_x(ob, x).with_shift(sh));
        }

        if let Some(ub) = under_b {
            let gap = self.params.lower_limit_gap_min.clone() * &s;
            let drop = self.params.lower_limit_baseline_drop_min.clone() * &s;

            // The lower relation mirrors the upper relation: limit ascent
            // participates only in the edge-gap inequality.
            let offset = drop.max(&(&gap + &ub.height));
            let sh = &op_d + &offset;

            depth = depth.max(&(&sh + &ub.depth));
            let x = &((&width - &ub.width) / &Dim::from_i64(2)) - &slant;
            kids.push(shift_x(ub, x).with_shift(-sh));
        }

        Item {
            class: Some(AtomKind::Op),
            bx: MathBox {
                width,
                height,
                depth,
                italic: Dim::zero(),
                shift: Dim::zero(),
                content: BoxContent::Overlap(kids),
            },
        }
    }

    fn not_overlay(&self, base: &MathNode, b: MathBox, style: MathStyle) -> Result<Item, Error> {
        // Prefer the face's negated glyph, keeping the original spacing class.
        let class = class_of(base, style);
        if let BoxContent::Glyph { ch, .. } = &b.content {
            let negated = match ch {
                '=' => Some('≠'), '≡' => Some('≢'), '∈' => Some('∉'), '∋' => Some('∌'),
                '⊂' => Some('⊄'), '⊃' => Some('⊅'), '⊆' => Some('⊈'), '⊇' => Some('⊉'),
                '∃' => Some('∄'), '≤' => Some('≰'), '≥' => Some('≱'),
                _ => None,
            };
            if let Some(bx) = negated.and_then(|c| self.math_symbol(c, style).ok()) {
                return Ok(Item { class, bx });
            }
        }
        let slash = match self.math_symbol('\u{0338}', style) {
            Ok(bx) => bx,
            Err(_) => self.math_symbol('/', style)?,
        };
        // A combining slash is drawn to the left of its zero-width origin.
        // Use its ink interval for centering and for the enclosing SVG bounds.
        let ink = match &slash.content {
            BoxContent::Glyph { glyph_id, scale, outline: None, .. } => self.font
                .horizontal_ink(*glyph_id)
                .map(|(left, right)| (left * scale, right * scale)),
            _ => None,
        };
        let (left, right) = ink.unwrap_or_else(|| (Dim::zero(), slash.width.clone()));
        let width = b.width.max(&(&right - &left));
        let two = Dim::from_i64(2);
        let b_axis = &(&b.height - &b.depth) / &two;
        let s_axis = &(&slash.height - &slash.depth) / &two;
        let raise = &b_axis - &s_axis;
        let x = (&width - &left - &right) / &two;
        let height = b.height.max(&(&slash.height + &raise));
        let depth = b.depth.max(&(&slash.depth - &raise).clamp_nonneg());
        Ok(Item {
            class,
            bx: MathBox {
                width: width.clone(),
                height,
                depth,
                italic: Dim::zero(),
                shift: Dim::zero(),
                content: BoxContent::Overlap(vec![
                    center_in(b, &width),
                    shift_x(slash, x).with_shift(raise),
                ]),
            },
        })
    }

    fn accent(&self, base: &MathNode, kind: AccentKind, style: MathStyle) -> Result<Item, Error> {
        let b = self.take_box()?;
        if kind == AccentKind::Not {
            return self.not_overlay(base, b, style);
        }
        if kind == AccentKind::Boxed {
            return Ok(Item {
                class: Some(AtomKind::Ord),
                bx: self.boxed_frame(b, style),
            });
        }
        if matches!(
            kind,
            AccentKind::Cancel | AccentKind::BCancel | AccentKind::XCancel
        ) {
            let mut kids = vec![b.clone()];
            kids.extend(self.cancel_lines(&b, kind, style));
            return Ok(Item {
                class: Some(AtomKind::Ord),
                bx: MathBox {
                    width: b.width.clone(),
                    height: b.height.clone(),
                    depth: b.depth.clone(),
                    italic: Dim::zero(),
                    shift: Dim::zero(),
                    content: BoxContent::Overlap(kids),
                },
            });
        }
        if matches!(kind, AccentKind::Overline | AccentKind::Underline) {
            return self.bar_rule(b, kind == AccentKind::Underline, style);
        }
        let mut acc = self.accent_glyph(kind, style)?;
        let stretchy = is_stretchy_accent(kind);
        let hat_tilde = is_hat_tilde_accent(kind);

        if matches!(kind, AccentKind::WideHat | AccentKind::WideTilde) {
            acc = self.wide_hat_tilde_glyph(acc, &b.width, kind, style)?;
        } else if stretchy {
            acc = self.stretch_h(acc, &b.width, style)?;
        }

        if is_under_accent(kind) {
            return Ok(Item {
                class: Some(AtomKind::Ord),
                bx: self.place_under(b, acc, style),
            });
        }

        let nucleus_width = hat_tilde_nucleus_width(&b, kind);

        let x_off = if hat_tilde {
            self.hat_tilde_accent_x_off(&b, &acc, style)
        } else if stretchy {
            let extra = &b.width - &acc.width;
            &extra / &Dim::from_i64(2)
        } else {
            self.accent_x_off(&b, &acc, kind)
        };

        // Hat/tilde compatibility keeps AccentBaseHeight even when
        // the recursively laid-out nucleus is cramped. The generic
        // path retains the 2.x flattened-height rule for other accents.
        let raise = if hat_tilde {
            self.hat_tilde_accent_raise(&b, style)
        } else {
            self.accent_raise(&b, kind, style)
        };

        let mut placed = overlay_accent(b, acc, x_off, raise);

        if let Some(width) = nucleus_width {
            placed.width = width;
        }

        Ok(Item {
            class: Some(AtomKind::Ord),
            bx: placed,
        })
    }

    fn accent_glyph(&self, kind: AccentKind, style: MathStyle) -> Result<MathBox, Error> {
        for &ch in accent_candidates(kind) {
            if let Ok(bx) = self.glyph(ch, style) {
                return Ok(bx);
            }
        }
        Err(Error::Unsupported {
            what: format!("accent {}", kind.gold()),
        })
    }

    // STIX exposes wide hat/tilde variants from
    // the combining U+0302/U+0303 constructions, not from the spacing
    // glyph used for the fixed accent. Take the smallest variant at
    // least as wide as the nucleus so the accent can overhang. If none
    // covers, keep the widest. The spacing glyph is the fallback.
    fn wide_hat_tilde_glyph(
        &self,
        fixed: MathBox,
        target_width: &Dim,
        kind: AccentKind,
        style: MathStyle,
    ) -> Result<MathBox, Error> {
        let seed_ch = match kind {
            AccentKind::WideHat => '\u{0302}',
            AccentKind::WideTilde => '\u{0303}',
            _ => return Ok(fixed),
        };

        let seed = self.font.glyph(seed_ch)?;

        let mut selected = fixed;
        let mut selected_width = selected.width.clone();
        let mut covered = selected_width
            .cmp(target_width)
            .is_some_and(|ordering| ordering != Ordering::Less);

        for glyph_id in self.font.horizontal_variants(seed.glyph_id) {
            if glyph_id == seed.glyph_id {
                continue;
            }

            let candidate = self.glyph_id(seed_ch, glyph_id, style)?;

            if candidate.width.is_zero() {
                continue;
            }

            let covers = candidate
                .width
                .cmp(target_width)
                .is_some_and(|ordering| ordering != Ordering::Less);
            let narrower = candidate
                .width
                .cmp(&selected_width)
                .is_some_and(|ordering| ordering == Ordering::Less);
            let wider = candidate
                .width
                .cmp(&selected_width)
                .is_some_and(|ordering| ordering == Ordering::Greater);

            if covers && (!covered || narrower) {
                selected_width = candidate.width.clone();
                selected = candidate;
                covered = true;
            } else if !covered && wider {
                selected_width = candidate.width.clone();
                selected = candidate;
            }
        }

        Ok(selected)
    }

    // MATH TopAccentAttachment is expressed in font em. Box
    // coordinates are already scaled to the current math style,
    // therefore the attachment coordinate must use the same scale.
    fn hat_tilde_accent_x_off(&self, base: &MathBox, acc: &MathBox, style: MathStyle) -> Dim {
        let scale = self.params.scale(style);

        let two = Dim::from_i64(2);

        let base_att = single_glyph_id(base)
            .and_then(|glyph_id| self.font.top_accent_attachment(glyph_id))
            .map_or_else(|| &base.width / &two, |value| value * &scale);

        let acc_att = single_glyph_id(acc)
            .and_then(|glyph_id| self.font.top_accent_attachment(glyph_id))
            .map_or_else(|| &acc.width / &two, |value| value * &scale);

        &base_att - &acc_att
    }

    // AccentBaseHeight is the largest base ink height that needs no
    // vertical raise. Hat/tilde keep this rule for nested cramped
    // nuclei instead of switching to FlattenedAccentBaseHeight.
    fn hat_tilde_accent_raise(&self, base: &MathBox, style: MathStyle) -> Dim {
        let base_height = &self.params.accent_base_height * &self.params.scale(style);

        (&base.height - &base_height).clamp_nonneg()
    }
    fn cancelto(
        &self,
        _value: &MathNode,
        _expr: &MathNode,
        style: MathStyle,
    ) -> Result<Item, Error> {
        let b = self.take_box()?;
        let val = self.take_box()?;
        let mut kids = vec![b.clone()];
        kids.extend(self.cancel_lines(&b, AccentKind::Cancel, style));
        let gap = self.params.space_after_script.clone() * self.params.scale(style);
        let val_x = &b.width + &gap;
        let val_shift = &b.height + &val.depth;
        let val_w = val.width.clone();
        let val_h = val.height.clone();
        kids.push(shift_x(val, val_x.clone()).with_shift(val_shift.clone()));
        let width = &val_x + &val_w;
        let height = b.height.max(&(&val_shift + &val_h));
        Ok(Item {
            class: Some(AtomKind::Ord),
            bx: MathBox {
                width,
                height,
                depth: b.depth.clone(),
                italic: Dim::zero(),
                shift: Dim::zero(),
                content: BoxContent::Overlap(kids),
            },
        })
    }

    fn boxed_frame(&self, inner: MathBox, style: MathStyle) -> MathBox {
        let pad = self.params.mu(style) * Dim::from_i64(3);
        let thick = self.params.fraction_rule_thickness.clone() * self.params.scale(style);
        frame_wrap(thick, None, pad_box(inner, &pad))
    }

    fn bar_rule(&self, b: MathBox, under: bool, style: MathStyle) -> Result<Item, Error> {
        let s = self.params.scale(style);
        let gap = if under {
            self.params.underbar_vertical_gap.clone() * &s
        } else {
            self.params.overbar_vertical_gap.clone() * &s
        };
        let thick = if under {
            self.params.underbar_rule_thickness.clone() * &s
        } else {
            self.params.overbar_rule_thickness.clone() * &s
        };
        let extra = if under {
            self.params.underbar_extra_descender.clone() * &s
        } else {
            self.params.overbar_extra_ascender.clone() * &s
        };
        let mut height = b.height.clone();
        let mut depth = b.depth.clone();
        let bar = if under {
            depth = &depth + &gap + &thick + &extra;
            MathBox::rule(b.width.clone(), thick, Dim::zero()).with_shift(-(&b.depth + &gap))
        } else {
            height = &height + &gap + &thick + &extra;
            MathBox::rule(b.width.clone(), thick, Dim::zero()).with_shift(&b.height + &gap)
        };
        Ok(Item {
            class: Some(AtomKind::Ord),
            bx: MathBox {
                width: b.width.clone(),
                height,
                depth,
                italic: Dim::zero(),
                shift: Dim::zero(),
                content: BoxContent::Overlap(vec![b, bar]),
            },
        })
    }

    fn cancel_lines(&self, b: &MathBox, kind: AccentKind, style: MathStyle) -> Vec<MathBox> {
        let t = self.params.fraction_rule_thickness.clone() * self.params.scale(style);
        let w = b.width.clone();
        let h = b.height.clone();
        let d = b.depth.clone();
        let mk = |x1: Dim, y1: Dim, x2: Dim, y2: Dim| MathBox {
            width: w.clone(),
            height: h.clone(),
            depth: d.clone(),
            italic: Dim::zero(),
            shift: Dim::zero(),
            content: BoxContent::Line {
                x1,
                y1,
                x2,
                y2,
                thickness: t.clone(),
            },
        };
        match kind {
            AccentKind::Cancel => vec![mk(Dim::zero(), -d.clone(), w.clone(), h.clone())],
            AccentKind::BCancel => vec![mk(Dim::zero(), h.clone(), w.clone(), -d.clone())],
            AccentKind::XCancel => vec![
                mk(Dim::zero(), -d.clone(), w.clone(), h.clone()),
                mk(Dim::zero(), h.clone(), w.clone(), -d.clone()),
            ],
            _ => Vec::new(),
        }
    }

    fn accent_x_off(&self, base: &MathBox, acc: &MathBox, kind: AccentKind) -> Dim {
        let two = Dim::from_i64(2);
        let base_att = first_glyph_id(base)
            .and_then(|id| self.font.top_accent_attachment(id))
            .unwrap_or_else(|| (&base.width + &base.italic) / &two);
        let acc_att = first_glyph_id(acc)
            .and_then(|id| self.font.top_accent_attachment(id))
            .unwrap_or_else(|| &acc.width / &two);
        match kind {
            AccentKind::Vec | AccentKind::Overrightarrow | AccentKind::Underrightarrow => {
                &base.width + &base.italic - &acc.width
            }
            AccentKind::Acute => &base_att - &acc_att + &(&acc.width / &Dim::from_i64(4)),
            AccentKind::Grave => &base_att - &acc_att - &(&acc.width / &Dim::from_i64(4)),
            _ => &base_att - &acc_att,
        }
    }

    /// Vertical shift of an over-accent glyph.
    ///
    /// Diacritic glyphs are drawn to sit on a base of `AccentBaseHeight`, so
    /// TeX's rule applies: lift only by how far the base rises above that
    /// height. Arrow and brace glyphs sit on the baseline and clear the base.
    /// The branch is chosen by kind, not glyph advance: STIX spacing
    /// diacritics (`ˆ`, `˙`, ...) have non-zero advance.
    fn accent_raise(&self, base: &MathBox, kind: AccentKind, style: MathStyle) -> Dim {
        let s = self.params.scale(style);
        let abh = if style.is_cramped() {
            &self.params.flattened_accent_base_height * &s
        } else {
            &self.params.accent_base_height * &s
        };
        if is_diacritic_accent(kind) {
            (&base.height - &abh).clamp_nonneg()
        } else {
            base.height.max(&abh)
        }
    }

    fn place_under(&self, base: MathBox, acc: MathBox, style: MathStyle) -> MathBox {
        let s = self.params.scale(style);
        let gap = self.params.underbar_vertical_gap.clone() * &s;
        let extra = self.params.underbar_extra_descender.clone() * &s;
        let raise = -(&base.depth + &gap + &acc.height);
        let width = base.width.max(&acc.width);
        let depth = &base.depth + &gap + &acc.height + &acc.depth + &extra;
        MathBox {
            width: width.clone(),
            height: base.height.clone(),
            depth,
            italic: Dim::zero(),
            shift: Dim::zero(),
            content: BoxContent::Overlap(vec![
                center_in(base, &width),
                center_in(acc, &width).with_shift(raise),
            ]),
        }
    }

    fn take_number(&self) -> Option<String> {
        let i = self.idx.get();
        self.idx.set(i + 1);
        self.numbers.assigned(i).map(str::to_string)
    }

    fn number_box(&self, s: &str, style: MathStyle) -> Result<MathBox, Error> {
        Ok(self.text_run(s, TextStyle::Rm, style)?.bx)
    }

    fn attach_number(&self, body: MathBox, num: Option<MathBox>, style: MathStyle) -> MathBox {
        let Some(num) = num else {
            return body;
        };
        let gap = self.params.em(style);
        MathBox::hpack(vec![body, MathBox::kern(gap), num])
    }

    fn reference(&self, key: &str, style: MathStyle) -> Result<Item, Error> {
        let s = self.numbers.lookup(key).ok_or_else(|| Error::Unsupported {
            what: format!("undefined label {key}"),
        })?;
        self.text_run(s, TextStyle::Rm, style)
    }

    fn tag_box(&self, star: bool, _body: &MathNode, style: MathStyle) -> Result<Item, Error> {
        let inner = self.take_box()?;
        let bx = if star {
            inner
        } else {
            let open = self.glyph('(', style)?;
            let close = self.glyph(')', style)?;
            MathBox::hpack(vec![open, inner, close])
        };
        Ok(Item {
            class: Some(AtomKind::Ord),
            bx,
        })
    }

    fn substack(&self, lines: &[MathNode], style: MathStyle) -> Result<Item, Error> {
        if lines.is_empty() {
            return Ok(Item {
                class: Some(AtomKind::Ord),
                bx: MathBox::empty(),
            });
        }

        // AMSMath subarray rows are always Script style,
        // even when the surrounding expression is already Script.
        let mut laid = Vec::with_capacity(lines.len());

        for _line in lines {
            laid.push(self.take_box()?);
        }

        let width = laid
            .iter()
            .fold(Dim::zero(), |current, row| current.max(&row.width));

        let rows: Vec<_> = laid.into_iter().map(|row| center_in(row, &width)).collect();

        let gaps = self.substack_interrow_gaps(&rows);

        let stack = self.amsmath_stack(rows, &gaps, &[], VerticalAlign::Center, style);

        // Large-operator limit placement overwrites the outer
        // MathBox::shift. Keep substack vcentering on the child.
        Ok(Item {
            class: Some(AtomKind::Ord),
            bx: shifted_hpack(vec![stack]),
        })
    }

    fn substack_interrow_gaps(&self, rows: &[MathBox]) -> Vec<Dim> {
        rows.windows(2)
            .map(|pair| {
                let candidate = &(&self.substack.baseline_skip - &pair[0].depth) - &pair[1].height;

                if candidate
                    .cmp(&self.substack.line_skip)
                    .is_some_and(|ordering| ordering != Ordering::Less)
                {
                    candidate
                } else {
                    self.substack.line_skip.clone()
                }
            })
            .collect()
    }

    fn matrix(
        &self,
        style_m: MatrixStyle,
        spec: &[ColSpec],
        rows: &[EnvRow],
        style: MathStyle,
    ) -> Result<Item, Error> {
        if rows.is_empty() {
            return Ok(Item {
                bx: MathBox::empty(),
                class: Some(AtomKind::Inner),
            });
        }
        let body_style = if style_m.is_display_env() {
            MathStyle::Display
        } else {
            style
        };
        use MatrixStyle::*;
        match style_m {
            Align | AlignStar | Alignat(_) | AlignatStar(_) => self.align_env(style_m, rows, body_style, true),
            Aligned | PositionedAligned(_) | Alignedat(..) => self.amsmath_aligned(style_m, rows, body_style),
            Split => self.align_env(style_m, rows, body_style, false),
            Gather | GatherStar => self.gather_env(rows, body_style),
            Multline | MultlineStar => self.multline_env(rows, body_style),
            Equation | EquationStar => self.equation_env(rows, body_style),
            Array | PositionedArray(_) => self.array_env(style_m, spec, rows, body_style),
            _ => self.amsmath_grid(style_m, spec, rows, body_style),
        }
    }

    fn amsmath_grid(
        &self,
        env: MatrixStyle,
        spec: &[ColSpec],
        rows: &[EnvRow],
        style: MathStyle,
    ) -> Result<Item, Error> {
        let data = data_cells(rows)?;
        let cells = self.layout_environment_rows(&data)?;
        let mut baseline = self.tex_points_in_root_em(TEX_BASELINE_SKIP_PT);
        let skip = self.tex_points_in_root_em(TEX_LINE_SKIP_PT);
        let mut column_gap = self.tex_points_in_root_em(TEX_ARRAY_COLSEP_PT * 2);
        let mut alignment = spec.first().copied().unwrap_or(ColSpec::Center);
        let mut strut = baseline.clone();
        if env.is_cases() {
            column_gap = Dim::one();
            alignment = ColSpec::Left;
            strut = &baseline * Dim::ratio(6, 5);
        } else if matches!(env, MatrixStyle::Smallmatrix | MatrixStyle::Subarray) {
            baseline = self.tex_points_in_root_em(6);
            column_gap = self.params.em(MathStyle::Text) / Dim::from_i64(3);
            strut = Dim::zero();
        }
        let packed = self.build_amsmath_rows(
            cells, &column_gap, &strut, |_| alignment, |column| column > 0,
        );
        let gaps = match env {
            MatrixStyle::Subarray => self.substack_interrow_gaps(&packed),
            MatrixStyle::Gathered(_) => self.aligned_interrow_gaps(&packed),
            _ => self.tex_interrow_gaps(&packed, &baseline, &skip, &Dim::zero()),
        };
        let stack = self.amsmath_stack(packed, &gaps, rows, env.position(), style);
        let bx = self.wrap_amsmath_stack(stack, matrix_delims(env), style)?;
        Ok(Item { class: Some(AtomKind::Inner), bx })
    }

    fn amsmath_aligned(&self, env: MatrixStyle, rows: &[EnvRow], style: MathStyle) -> Result<Item, Error> {
        if rows.iter().any(|row| !matches!(row, EnvRow::Cells { .. })) {
            return self.align_env(env, rows, style, false);
        }

        let cells = self.layout_environment_rows(&data_cells(rows)?)?;

        let pair_gap = self.tex_points_in_root_em(TEX_MIN_ALIGN_SEP_PT);

        let packed_rows = self.build_amsmath_rows(
            cells,
            &pair_gap,
            &self.tex_points_in_root_em(TEX_BASELINE_SKIP_PT),
            |column| {
                if column % 2 == 0 {
                    ColSpec::Right
                } else {
                    ColSpec::Left
                }
            },
            |column| env.pairs().is_none() && column > 0 && column % 2 == 0,
        );

        let gaps = self.aligned_interrow_gaps(&packed_rows);

        let stack = self.amsmath_stack(packed_rows, &gaps, rows, env.position(), style);

        let bx = self.wrap_amsmath_stack(stack, (None, None), style)?;

        Ok(Item {
            class: Some(AtomKind::Inner),
            bx,
        })
    }

    fn tex_points_in_root_em(&self, points: i64) -> Dim {
        Dim::from_i64(points) / &self.root_em_size_pt
    }

    fn layout_environment_rows(
        &self,
        rows: &[&[MathNode]],
    ) -> Result<Vec<Vec<MathBox>>, Error> {
        rows.iter()
            .map(|row| {
                row.iter()
                    .map(|_cell| self.take_box())
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect()
    }

    fn amsmath_strut(stretch: &Dim) -> MathBox {
        MathBox::rule(
            Dim::zero(),
            &Dim::ratio(7, 10) * stretch,
            &Dim::ratio(3, 10) * stretch,
        )
    }

    fn build_amsmath_rows(
        &self,
        rows: Vec<Vec<MathBox>>,
        gap: &Dim,
        strut_stretch: &Dim,
        align_for_column: impl Fn(usize) -> ColSpec,
        gap_before_column: impl Fn(usize) -> bool,
    ) -> Vec<MathBox> {
        let ncols = rows.iter().map(Vec::len).max().unwrap_or(0);

        let mut widths = vec![Dim::zero(); ncols];

        for row in &rows {
            for (column, cell) in row.iter().enumerate() {
                widths[column] = widths[column].max(&cell.width);
            }
        }

        rows.into_iter()
            .map(|mut row| {
                while row.len() < ncols {
                    row.push(MathBox::empty());
                }

                let mut parts = Vec::with_capacity(row.len().saturating_mul(2).saturating_add(1));

                parts.push(Self::amsmath_strut(strut_stretch));

                for (column, cell) in row.into_iter().enumerate() {
                    if gap_before_column(column) {
                        parts.push(MathBox::kern(gap.clone()));
                    }

                    parts.push(align_in(cell, &widths[column], align_for_column(column)));
                }

                MathBox::hpack(parts)
            })
            .collect()
    }

    fn aligned_interrow_gaps(&self, rows: &[MathBox]) -> Vec<Dim> {
        let jot = self.tex_points_in_root_em(TEX_JOT_PT);
        let baseline_skip = &self.tex_points_in_root_em(TEX_BASELINE_SKIP_PT) + &jot;
        let line_skip = &self.tex_points_in_root_em(TEX_LINE_SKIP_PT) + &jot;

        self.tex_interrow_gaps(rows, &baseline_skip, &line_skip, &jot)
    }

    // TeX appends \baselineskip - prevdepth - height when that glue is
    // at least \lineskiplimit, and \lineskip otherwise.
    fn tex_interrow_gaps(
        &self,
        rows: &[MathBox],
        baseline_skip: &Dim,
        line_skip: &Dim,
        line_skip_limit: &Dim,
    ) -> Vec<Dim> {
        rows.windows(2)
            .map(|pair| {
                let candidate = &(baseline_skip - &pair[0].depth) - &pair[1].height;

                if matches!(candidate.cmp(line_skip_limit), Some(Ordering::Less)) {
                    line_skip.clone()
                } else {
                    candidate
                }
            })
            .collect()
    }

    fn extra_gap(&self, row: &EnvRow, style: MathStyle) -> Dim {
        match row {
            EnvRow::Cells { after: Some(value), .. } => self.length(value, style),
            _ => Dim::zero(),
        }
    }

    fn amsmath_stack(
        &self,
        rows: Vec<MathBox>,
        gaps: &[Dim],
        source: &[EnvRow],
        position: VerticalAlign,
        style: MathStyle,
    ) -> MathBox {
        debug_assert_eq!(gaps.len(), rows.len().saturating_sub(1));
        let mut children = Vec::with_capacity(rows.len().saturating_mul(2));
        let mut last_depth = rows.last().map(|r| r.depth.clone()).unwrap_or_else(Dim::zero);
        for (i, row) in rows.into_iter().enumerate() {
            children.push(row);
            let mut gap = gaps.get(i).cloned().unwrap_or_else(Dim::zero);
            if let Some(source) = source.get(i) {
                gap = gap + self.extra_gap(source, style);
                if i == gaps.len() {
                    last_depth = last_depth + &gap;
                }
            }
            if !gap.is_zero() {
                children.push(sep_row(gap));
            }
        }
        self.position_stack(children, last_depth, position, style)
    }

    // vpack puts the first baseline at zero. Move the whole child, so the
    // surrounding horizontal box records the adjusted height and depth.
    fn position_stack(
        &self, children: Vec<MathBox>, last_depth: Dim, position: VerticalAlign, style: MathStyle,
    ) -> MathBox {
        if children.is_empty() {
            return MathBox::empty();
        }
        let mut stack = MathBox::vpack(children);
        stack.shift = match position {
            VerticalAlign::Top => Dim::zero(),
            VerticalAlign::Bottom => &stack.depth - last_depth,
            VerticalAlign::Center => {
                let axis = &self.params.axis_height * &self.params.scale(style);
                (&stack.depth - &stack.height) / Dim::from_i64(2) + axis
            }
        };
        stack
    }

    fn wrap_amsmath_stack(
        &self,
        stack: MathBox,
        delims: (Option<char>, Option<char>),
        style: MathStyle,
    ) -> Result<MathBox, Error> {
        let scale = self.params.scale(style);

        let axis = &self.params.axis_height * &scale;

        let effective_height = (&stack.height + &stack.shift).clamp_nonneg();

        let effective_depth = (&stack.depth - &stack.shift).clamp_nonneg();

        let needed = self.delimiter_target(&effective_height, &effective_depth, &axis);

        let mut children = Vec::with_capacity(3);

        if let Some(ch) = delims.0 {
            children.push(self.center_delimiter(self.sized_glyph(ch, &needed, style)?, &axis));
        }

        children.push(stack);

        if let Some(ch) = delims.1 {
            children.push(self.center_delimiter(self.sized_glyph(ch, &needed, style)?, &axis));
        }

        Ok(shifted_hpack(children))
    }

    fn align_env(&self, env: MatrixStyle, rows: &[EnvRow], style: MathStyle, numbered: bool) -> Result<Item, Error> {
        let mut math_rows: Vec<Vec<MathBox>> = Vec::new();
        let mut nums: Vec<Option<MathBox>> = Vec::new();
        let mut extras: Vec<RowKind> = Vec::new();
        for row in rows {
            match row {
                EnvRow::Hline => {
                    extras.push(RowKind::Hline);
                }
                EnvRow::Intertext(_) => {
                    extras.push(RowKind::Intertext(Box::new(self.take_box()?)));
                }
                EnvRow::Cells { cells, .. } => {
                    let mut rboxes = Vec::new();
                    for _cell in cells {
                        rboxes.push(self.take_box()?);
                    }
                    math_rows.push(rboxes);
                    extras.push(RowKind::Cells);
                    if numbered {
                        nums.push(match self.take_number() {
                            Some(s) => Some(self.number_box(&s, MathStyle::Text)?),
                            None => None,
                        });
                    }
                }
            }
        }
        self.finish_align(math_rows, nums, extras, style, env, rows)
    }

    fn finish_align(
        &self,
        math_rows: Vec<Vec<MathBox>>,
        nums: Vec<Option<MathBox>>,
        extras: Vec<RowKind>,
        style: MathStyle,
        env: MatrixStyle,
        rows: &[EnvRow],
    ) -> Result<Item, Error> {
        let ncols = math_rows.iter().map(Vec::len).max().unwrap_or(0);
        let mut col_w = vec![Dim::zero(); ncols];
        for row in &math_rows {
            for (j, cell) in row.iter().enumerate() {
                col_w[j] = col_w[j].max(&cell.width);
            }
        }
        let pair_sep = self.params.em(style);
        let row_sep = self.params.em(style) / Dim::from_i64(5);
        let mut packed = Vec::new();
        let mut mi = 0;
        for (extra, source) in extras.into_iter().zip(rows) {
            match extra {
                RowKind::Hline => {
                    return Err(Error::Unsupported {
                        what: "hline in align".into(),
                    });
                }
                RowKind::Intertext(t) => {
                    if !packed.is_empty() {
                        packed.push(sep_row(row_sep.clone()));
                    }
                    packed.push(*t);
                }
                RowKind::Cells => {
                    if !packed.is_empty() {
                        packed.push(sep_row(row_sep.clone()));
                    }
                    let mut parts = Vec::new();
                    let row = pad_row(math_rows[mi].clone(), ncols);
                    for (j, cell) in row.into_iter().enumerate() {
                        if env.pairs().is_none() && j > 0 && j % 2 == 0 {
                            parts.push(MathBox::kern(pair_sep.clone()));
                        }
                        let align = if j % 2 == 0 {
                            ColSpec::Right
                        } else {
                            ColSpec::Left
                        };
                        parts.push(align_in(cell, &col_w[j], align));
                    }
                    let mut body = MathBox::hpack(parts);
                    if !nums.is_empty() {
                        body = self.attach_number(body, nums[mi].clone(), style);
                    }
                    packed.push(body);
                    mi += 1;
                }
            }
            let gap = self.extra_gap(source, style);
            if !gap.is_zero() {
                packed.push(sep_row(gap));
            }
        }
        Ok(Item {
            class: Some(AtomKind::Inner),
            bx: MathBox::vpack(packed),
        })
    }

    fn gather_env(&self, rows: &[EnvRow], style: MathStyle) -> Result<Item, Error> {
        let row_sep = self.params.em(style) / Dim::from_i64(5);
        let mut bodies = Vec::new();
        let mut kinds = Vec::new();
        for row in rows {
            match row {
                EnvRow::Hline => {
                    return Err(Error::Unsupported {
                        what: "hline in gather".into(),
                    });
                }
                EnvRow::Intertext(_) => {
                    kinds.push(RowKind::Intertext(Box::new(self.take_box()?)));
                }
                EnvRow::Cells { .. } => {
                    bodies.push(self.take_box()?);
                    kinds.push(RowKind::Cells);
                }
            }
        }
        let max_w = bodies.iter().fold(Dim::zero(), |w, b| w.max(&b.width));
        let mut packed = Vec::new();
        let mut bi = 0;
        for (kind, source) in kinds.into_iter().zip(rows) {
            if !packed.is_empty() {
                packed.push(sep_row(row_sep.clone()));
            }
            match kind {
                RowKind::Intertext(t) => packed.push(*t),
                RowKind::Cells => {
                    let body = align_in(bodies[bi].clone(), &max_w, ColSpec::Center);
                    let num = match self.take_number() {
                        Some(s) => Some(self.number_box(&s, MathStyle::Text)?),
                        None => None,
                    };
                    packed.push(self.attach_number(body, num, style));
                    bi += 1;
                }
                RowKind::Hline => {}
            }
            let gap = self.extra_gap(source, style);
            if !gap.is_zero() {
                packed.push(sep_row(gap));
            }
        }
        Ok(Item {
            class: Some(AtomKind::Inner),
            bx: MathBox::vpack(packed),
        })
    }

    fn multline_env(&self, rows: &[EnvRow], style: MathStyle) -> Result<Item, Error> {
        let data = data_cells(rows)?;
        if data.is_empty() {
            let _ = self.take_number();
            return Ok(Item {
                bx: MathBox::empty(),
                class: Some(AtomKind::Inner),
            });
        }
        let mut bodies = Vec::new();
        for _row in &data {
            bodies.push(self.take_box()?);
        }
        let max_w = bodies.iter().fold(Dim::zero(), |w, b| w.max(&b.width));
        let n = bodies.len();
        let row_sep = self.params.em(style) / Dim::from_i64(5);
        let mut packed = Vec::new();
        for (i, b) in bodies.into_iter().enumerate() {
            if i > 0 {
                packed.push(sep_row(row_sep.clone()));
            }
            let align = if i == 0 {
                ColSpec::Left
            } else if i + 1 == n {
                ColSpec::Right
            } else {
                ColSpec::Center
            };
            let mut line = align_in(b, &max_w, align);
            if i + 1 == n {
                if let Some(number) = self.take_number() {
                    line = self.attach_number(line, Some(self.number_box(&number, MathStyle::Text)?), style);
                }
            }
            packed.push(line);
            let gap = self.extra_gap(&rows[i], style);
            if !gap.is_zero() {
                packed.push(sep_row(gap));
            }
        }
        Ok(Item {
            class: Some(AtomKind::Inner),
            bx: MathBox::vpack(packed),
        })
    }

    fn equation_env(&self, rows: &[EnvRow], style: MathStyle) -> Result<Item, Error> {
        let _data = data_cells(rows)?;
        let body = self.take_box()?;
        let num = match self.take_number() {
            Some(s) => Some(self.number_box(&s, MathStyle::Text)?),
            None => None,
        };
        Ok(Item {
            class: Some(AtomKind::Inner),
            bx: self.attach_number(body, num, style),
        })
    }

    fn array_env(
        &self,
        env: MatrixStyle,
        spec: &[ColSpec],
        rows: &[EnvRow],
        style: MathStyle,
    ) -> Result<Item, Error> {
        let thick = self.params.fraction_rule_thickness.clone() * self.params.scale(style);
        let padding = self.tex_points_in_root_em(TEX_ARRAY_COLSEP_PT);
        let strut = Self::amsmath_strut(&self.tex_points_in_root_em(TEX_BASELINE_SKIP_PT));
        let clearance = self.tex_points_in_root_em(TEX_LINE_SKIP_PT);
        let mut kinds = Vec::new();
        let mut data: Vec<Vec<MathBox>> = Vec::new();
        let mut ncols_data = 0;
        for row in rows {
            match row {
                EnvRow::Hline => kinds.push(RowKind::Hline),
                EnvRow::Intertext(_) => {
                    kinds.push(RowKind::Intertext(Box::new(self.take_box()?)));
                }
                EnvRow::Cells { cells, .. } => {
                    let mut rboxes = Vec::new();
                    for _cell in cells {
                        rboxes.push(self.take_box()?);
                    }
                    ncols_data = ncols_data.max(rboxes.len());
                    data.push(rboxes);
                    kinds.push(RowKind::Cells);
                }
            }
        }
        let mut spec: Vec<ColSpec> = if spec.is_empty() {
            vec![ColSpec::Center; ncols_data]
        } else {
            spec.to_vec()
        };
        let mut ndata = spec.iter().filter(|c| !c.is_rule() && **c != ColSpec::NoSpace).count();
        while ndata < ncols_data {
            spec.push(ColSpec::Center);
            ndata += 1;
        }
        for row in &mut data {
            while row.len() < ndata {
                row.push(MathBox::empty());
            }
        }
        let mut col_w: Vec<Dim> = spec
            .iter()
            .map(|c| {
                if c.is_rule() {
                    thick.clone()
                } else {
                    Dim::zero()
                }
            })
            .collect();
        for row in &data {
            let mut dj = 0;
            for (j, sp) in spec.iter().enumerate() {
                if sp.is_rule() || *sp == ColSpec::NoSpace {
                    continue;
                }
                if dj < row.len() {
                    col_w[j] = col_w[j].max(&row[dj].width);
                }
                dj += 1;
            }
        }
        // Each data cell contributes half the normal gap on either side,
        // unless the preamble explicitly removed it with @{}.
        let pad = |j: usize| {
            let data = !spec[j].is_rule() && spec[j] != ColSpec::NoSpace;
            (
                data && (j == 0 || spec[j - 1] != ColSpec::NoSpace),
                data && spec.get(j + 1) != Some(&ColSpec::NoSpace),
            )
        };
        let mut table_w = Dim::zero();
        for (j, width) in col_w.iter().enumerate() {
            let (left, right) = pad(j);
            if left { table_w = table_w + &padding; }
            if right { table_w = table_w + &padding; }
            table_w = table_w + width;
        }
        let mut packed = Vec::new();
        let mut di = 0;
        let mut last_depth = Dim::zero();
        for (i, (kind, source)) in kinds.into_iter().zip(rows).enumerate() {
            match kind {
                RowKind::Hline => {
                    packed.push(MathBox::rule(table_w.clone(), thick.clone(), Dim::zero()));
                    last_depth = last_depth + &thick;
                }
                RowKind::Intertext(t) => {
                    if !packed.is_empty() {
                        packed.push(sep_row(clearance.clone()));
                    }
                    last_depth = t.depth.clone();
                    packed.push(*t);
                }
                RowKind::Cells => {
                    let row = &data[di];
                    let mut rh = Dim::zero();
                    let mut rd = Dim::zero();
                    for c in row {
                        rh = rh.max(&c.height);
                        rd = rd.max(&c.depth);
                    }
                    // A tall ascender can fill the entire strut. Leave ink clearance
                    // below a horizontal rule and under each row, even for fractions.
                    if i > 0 && matches!(rows[i - 1], EnvRow::Hline | EnvRow::Intertext(_)) {
                        rh = rh + &clearance;
                    }
                    let gap = self.extra_gap(source, style);
                    rh = rh.max(&strut.height);
                    rd = (&rd + &clearance).max(&strut.depth) + gap.clamp_nonneg();
                    // Include positive skips inside the data row so that | extends
                    // to the next row. A negative skip overlaps existing rules.
                    let mut parts = Vec::new();
                    let mut dj = 0;
                    for (j, sp) in spec.iter().enumerate() {
                        if *sp == ColSpec::NoSpace { continue; }
                        let (left, right) = pad(j);
                        if left { parts.push(MathBox::kern(padding.clone())); }
                        if sp.is_rule() {
                            parts.push(MathBox {
                                width: thick.clone(),
                                height: rh.clone(),
                                depth: rd.clone(),
                                italic: Dim::zero(),
                                shift: Dim::zero(),
                                content: BoxContent::Rule,
                            });
                        } else {
                            let cell = row.get(dj).cloned().unwrap_or_else(MathBox::empty);
                            parts.push(align_in(cell, &col_w[j], *sp));
                            dj += 1;
                        }
                        if right { parts.push(MathBox::kern(padding.clone())); }
                    }
                    let mut packed_row = MathBox::hpack(parts);
                    packed_row.height = rh;
                    packed_row.depth = rd.clone();
                    last_depth = rd;
                    packed.push(packed_row);
                    if gap.cmp(&Dim::zero()) == Some(Ordering::Less) {
                        last_depth = last_depth + &gap;
                        packed.push(sep_row(gap));
                    }
                    di += 1;
                }
            }
        }
        Ok(Item {
            class: Some(AtomKind::Inner),
            bx: shifted_hpack(vec![self.position_stack(packed, last_depth, env.position(), style)]),
        })
    }
}

fn shifted_hpack(children: Vec<MathBox>) -> MathBox {
    let mut width = Dim::zero();
    let mut height = Dim::zero();
    let mut depth = Dim::zero();
    for child in &children {
        width = &width + &child.width;
        height = height.max(&(&child.height + &child.shift).clamp_nonneg());
        depth = depth.max(&(&child.depth - &child.shift).clamp_nonneg());
    }
    MathBox {
        width,
        height,
        depth,
        italic: Dim::zero(),
        shift: Dim::zero(),
        content: BoxContent::HList(children),
    }
}

enum RowKind {
    Cells,
    Hline,
    Intertext(Box<MathBox>),
}

fn data_cells(rows: &[EnvRow]) -> Result<Vec<&[MathNode]>, Error> {
    let mut out = Vec::new();
    for r in rows {
        match r {
            EnvRow::Cells { cells, .. } => out.push(cells.as_slice()),
            EnvRow::Hline => {
                return Err(Error::Unsupported {
                    what: "hline in this environment".into(),
                });
            }
            EnvRow::Intertext(_) => {
                return Err(Error::Unsupported {
                    what: "intertext in this environment".into(),
                });
            }
        }
    }
    Ok(out)
}

fn sep_row(depth: Dim) -> MathBox {
    MathBox {
        width: Dim::zero(),
        height: Dim::zero(),
        depth,
        italic: Dim::zero(),
        shift: Dim::zero(),
        content: BoxContent::Empty,
    }
}

fn pad_row(mut row: Vec<MathBox>, ncols: usize) -> Vec<MathBox> {
    while row.len() < ncols {
        row.push(MathBox::empty());
    }
    row
}

fn align_in(inner: MathBox, width: &Dim, align: ColSpec) -> MathBox {
    if matches!(align, ColSpec::VRule) || inner.width.eq_dim(width) {
        return inner;
    }
    let extra = width - &inner.width;
    match align {
        ColSpec::Center => center_in(inner, width),
        ColSpec::Left => {
            let h = inner.height.clone();
            let d = inner.depth.clone();
            let mut packed = MathBox::hpack(vec![inner, MathBox::kern(extra)]);
            MathBox {
                width: packed.width.clone(),
                height: h,
                depth: d,
                italic: Dim::zero(),
                shift: Dim::zero(),
                content: std::mem::replace(&mut packed.content, BoxContent::Empty),
            }
        }
        ColSpec::Right => {
            let h = inner.height.clone();
            let d = inner.depth.clone();
            let mut packed = MathBox::hpack(vec![MathBox::kern(extra), inner]);
            MathBox {
                width: packed.width.clone(),
                height: h,
                depth: d,
                italic: Dim::zero(),
                shift: Dim::zero(),
                content: std::mem::replace(&mut packed.content, BoxContent::Empty),
            }
        }
        ColSpec::VRule | ColSpec::NoSpace => inner,
    }
}

fn color_wrap(c: Color, inner: MathBox) -> MathBox {
    MathBox {
        width: inner.width.clone(),
        height: inner.height.clone(),
        depth: inner.depth.clone(),
        italic: inner.italic.clone(),
        shift: inner.shift.clone(),
        content: BoxContent::Color(c, Box::new(inner)),
    }
}

fn back_color_wrap(c: Color, inner: MathBox) -> MathBox {
    MathBox {
        width: inner.width.clone(),
        height: inner.height.clone(),
        depth: inner.depth.clone(),
        italic: inner.italic.clone(),
        shift: inner.shift.clone(),
        content: BoxContent::BackColor(c, Box::new(inner)),
    }
}

fn frame_wrap(thickness: Dim, stroke: Option<Color>, inner: MathBox) -> MathBox {
    MathBox {
        width: inner.width.clone(),
        height: inner.height.clone(),
        depth: inner.depth.clone(),
        italic: Dim::zero(),
        shift: Dim::zero(),
        content: BoxContent::Frame {
            thickness,
            stroke,
            inner: Box::new(inner),
        },
    }
}

fn pad_box(inner: MathBox, pad: &Dim) -> MathBox {
    let w = &inner.width + pad + pad;
    let h = &inner.height + pad;
    let d = &inner.depth + pad;
    MathBox {
        width: w,
        height: h,
        depth: d,
        italic: Dim::zero(),
        shift: Dim::zero(),
        content: BoxContent::HList(vec![
            MathBox::kern(pad.clone()),
            inner,
            MathBox::kern(pad.clone()),
        ]),
    }
}

fn center_in(inner: MathBox, width: &Dim) -> MathBox {
    if inner.width.eq_dim(width) {
        return inner;
    }
    let extra = width - &inner.width;
    let half = &extra / &Dim::from_i64(2);
    let h = inner.height.clone();
    let d = inner.depth.clone();
    let mut packed = MathBox::hpack(vec![
        MathBox::kern(half.clone()),
        inner,
        MathBox::kern(&extra - &half),
    ]);
    MathBox {
        width: packed.width.clone(),
        height: h,
        depth: d,
        italic: Dim::zero(),
        shift: Dim::zero(),
        content: std::mem::replace(&mut packed.content, BoxContent::Empty),
    }
}

fn shift_x(inner: MathBox, x: Dim) -> MathBox {
    if x.is_zero() {
        return inner;
    }
    let h = inner.height.clone();
    let d = inner.depth.clone();
    let mut packed = MathBox::hpack(vec![MathBox::kern(x), inner]);
    MathBox {
        width: packed.width.clone(),
        height: h,
        depth: d,
        italic: Dim::zero(),
        shift: Dim::zero(),
        content: std::mem::replace(&mut packed.content, BoxContent::Empty),
    }
}

fn overlay_accent(base: MathBox, acc: MathBox, x_off: Dim, raise: Dim) -> MathBox {
    let origin = (-x_off.clone()).clamp_nonneg();
    let base_x = origin.clone();
    let acc_x = &origin + &x_off;
    let width = (&base_x + &base.width).max(&(&acc_x + &acc.width));
    let acc_top = &acc.height + &raise;
    let acc_bot = &raise - &acc.depth;
    let height = base.height.max(&acc_top);
    let depth = base.depth.max(&(-acc_bot).clamp_nonneg());
    MathBox {
        width,
        height,
        depth,
        italic: Dim::zero(),
        shift: Dim::zero(),
        content: BoxContent::Overlap(vec![
            shift_x(base, base_x),
            shift_x(acc, acc_x).with_shift(raise),
        ]),
    }
}

fn single_glyph_id(b: &MathBox) -> Option<u16> {
    let mut stack = vec![b];
    let mut found = None;
    while let Some(b) = stack.pop() {
        match &b.content {
            BoxContent::Glyph { glyph_id, outline: None, .. } => {
                if found.replace(*glyph_id).is_some() {
                    return None;
                }
            }
            BoxContent::HList(children) | BoxContent::VList(children) => {
                for child in children.iter().rev() {
                    if matches!(&child.content, BoxContent::Empty | BoxContent::Kern(_)) {
                        continue;
                    }
                    stack.push(child);
                }
            }
            BoxContent::Color(_, inner)
            | BoxContent::BackColor(_, inner)
            | BoxContent::Frame { inner, .. } => stack.push(inner),
            _ => return None,
        }
    }
    found
}

fn first_glyph_id(b: &MathBox) -> Option<u16> {
    let mut stack = vec![b];
    while let Some(b) = stack.pop() {
        match &b.content {
            BoxContent::Glyph { glyph_id, outline: None, .. } => return Some(*glyph_id),
            BoxContent::Glyph { outline: Some(_), .. } => return None,
            BoxContent::HList(v) | BoxContent::VList(v) | BoxContent::Overlap(v) => {
                for child in v.iter().rev() {
                    stack.push(child);
                }
            }
            BoxContent::Color(_, inner)
            | BoxContent::BackColor(_, inner)
            | BoxContent::Frame { inner, .. } => stack.push(inner),
            _ => {}
        }
    }
    None
}

fn is_tex_accent(kind: AccentKind) -> bool {
    matches!(
        kind,
        AccentKind::Hat
            | AccentKind::Check
            | AccentKind::Breve
            | AccentKind::Acute
            | AccentKind::Grave
            | AccentKind::Tilde
            | AccentKind::Bar
            | AccentKind::Vec
            | AccentKind::Dot
            | AccentKind::Ddot
            | AccentKind::Dddot
            | AccentKind::Ddddot
            | AccentKind::Ring
            | AccentKind::WideHat
            | AccentKind::WideTilde
            | AccentKind::Overleftarrow
            | AccentKind::Overrightarrow
            | AccentKind::Overleftrightarrow
            | AccentKind::Underleftarrow
            | AccentKind::Underrightarrow
            | AccentKind::Underleftrightarrow
            | AccentKind::Overbrace
            | AccentKind::Underbrace
    )
}

fn is_hat_tilde_accent(kind: AccentKind) -> bool {
    matches!(
        kind,
        AccentKind::Hat | AccentKind::WideHat | AccentKind::Tilde | AccentKind::WideTilde
    )
}

// TeX gives hat/tilde accent noads the horizontal width of their
// nucleus and lets the accent overhang. A direct math-character
// nucleus includes its MATH italic correction.
fn hat_tilde_nucleus_width(base: &MathBox, kind: AccentKind) -> Option<Dim> {
    if !matches!(
        kind,
        AccentKind::Hat | AccentKind::WideHat | AccentKind::Tilde | AccentKind::WideTilde
    ) {
        return None;
    }

    Some(match &base.content {
        BoxContent::Glyph { .. } => &base.width + &base.italic,

        _ => base.width.clone(),
    })
}

fn is_stretchy_accent(kind: AccentKind) -> bool {
    matches!(
        kind,
        AccentKind::WideHat
            | AccentKind::WideTilde
            | AccentKind::Overleftarrow
            | AccentKind::Overrightarrow
            | AccentKind::Overleftrightarrow
            | AccentKind::Underleftarrow
            | AccentKind::Underrightarrow
            | AccentKind::Underleftrightarrow
            | AccentKind::Overbrace
            | AccentKind::Underbrace
    )
}

fn is_diacritic_accent(kind: AccentKind) -> bool {
    matches!(
        kind,
        AccentKind::Hat
            | AccentKind::WideHat
            | AccentKind::Check
            | AccentKind::Breve
            | AccentKind::Acute
            | AccentKind::Grave
            | AccentKind::Tilde
            | AccentKind::WideTilde
            | AccentKind::Bar
            | AccentKind::Dot
            | AccentKind::Ddot
            | AccentKind::Dddot
            | AccentKind::Ddddot
            | AccentKind::Ring
    )
}

fn is_under_accent(kind: AccentKind) -> bool {
    matches!(
        kind,
        AccentKind::Underleftarrow
            | AccentKind::Underrightarrow
            | AccentKind::Underleftrightarrow
            | AccentKind::Underbrace
    )
}

fn accent_candidates(kind: AccentKind) -> &'static [char] {
    match kind {
        AccentKind::Hat | AccentKind::WideHat => &['ˆ', '\u{0302}'],
        AccentKind::Check => &['ˇ', '\u{030C}'],
        AccentKind::Breve => &['˘', '\u{0306}'],
        AccentKind::Acute => &['´', '\u{0301}'],
        AccentKind::Grave => &['`', '\u{0300}'],
        AccentKind::Tilde | AccentKind::WideTilde => &['˜', '\u{0303}'],
        AccentKind::Bar => &['¯', '\u{0304}'],
        AccentKind::Vec => &['→', '\u{20D7}'],
        AccentKind::Dot => &['˙', '\u{0307}'],
        AccentKind::Ddot => &['¨', '\u{0308}'],
        AccentKind::Dddot => &['\u{20DB}'],
        AccentKind::Ddddot => &['\u{20DC}'],
        AccentKind::Ring => &['˚', '\u{030A}'],
        AccentKind::Overleftarrow | AccentKind::Underleftarrow => &['←', '\u{27F5}'],
        AccentKind::Overrightarrow | AccentKind::Underrightarrow => &['→', '\u{27F6}'],
        AccentKind::Overleftrightarrow | AccentKind::Underleftrightarrow => &['↔', '\u{27F7}'],
        AccentKind::Overbrace => &['⏞'],
        AccentKind::Underbrace => &['⏟'],
        AccentKind::Not
        | AccentKind::Overline
        | AccentKind::Underline
        | AccentKind::Cancel
        | AccentKind::BCancel
        | AccentKind::XCancel
        | AccentKind::Boxed => &[],
    }
}

fn frac_math_style(kind: FracStyle, ambient: MathStyle) -> MathStyle {
    match kind {
        FracStyle::Frac | FracStyle::Binom => ambient,
        FracStyle::Dfrac | FracStyle::Dbinom | FracStyle::Cfrac
        | FracStyle::CfracLeft | FracStyle::CfracRight => MathStyle::Display,
        FracStyle::Tfrac | FracStyle::Tbinom => MathStyle::Text,
    }
}

// Only separators at this level belong to the current delimiter pair.
fn middle_row(body: &MathNode) -> Option<&[MathNode]> {
    match body {
        MathNode::Row(items) if matches!(items.get(1), Some(MathNode::Middle(_))) => Some(items),
        _ => None,
    }
}

// A standalone SVG cannot paint outside its viewport. Only formulas with
// \smash need this pass, after all internal spacing decisions have been made.
fn include_vertical_ink(root: &mut MathBox) {
    let mut top = root.height.clone();
    let mut bottom = root.depth.clone();
    let mut pending = vec![(&*root, Dim::zero())];
    while let Some((node, parent)) = pending.pop() {
        let y = parent + &node.shift;
        match &node.content {
            BoxContent::Empty | BoxContent::Kern(_) => continue,
            BoxContent::HList(items) | BoxContent::Overlap(items) => {
                pending.extend(items.iter().map(|item| (item, y.clone())));
            }
            BoxContent::VList(items) => {
                let mut below = Dim::zero();
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        below = below + &item.height;
                    }
                    pending.push((item, &y - &below));
                    below = below + &item.depth;
                }
            }
            BoxContent::Color(_, inner) | BoxContent::BackColor(_, inner)
            | BoxContent::Frame { inner, .. } => pending.push((inner, y.clone())),
            _ => {}
        }
        top = top.max(&(&node.height + &y));
        bottom = bottom.max(&(&node.depth - &y));
    }
    root.height = top;
    root.depth = bottom;
}

fn selected(mut node: &MathNode, style: MathStyle) -> &MathNode {
    while let MathNode::Choice(branches) = node {
        node = &branches[style.choice_index()];
    }
    node
}

// A whole \mathclap limit has no horizontal slot. Beside an inline sum
// it straddles the operator and the following atom. Stack it at the same
// local size, leaving ordinary scripts and explicit placements alone.
fn sum_placement(lower: Option<&MathNode>, upper: Option<&MathNode>, style: MathStyle) -> LimitPlacement {
    fn clapped(mut node: &MathNode, mut style: MathStyle) -> bool {
        loop {
            match selected(node, style) {
                MathNode::Group(MathGroup::Clap, body) => {
                    return !matches!(&**body, MathNode::Row(items) if items.is_empty());
                }
                MathNode::Group(MathGroup::Bold | MathGroup::Normal, body)
                | MathNode::Color(_, body) | MathNode::TextColor(_, body) => node = body,
                MathNode::Row(items) => {
                    let mut atoms = styled_atoms(items, style);
                    let Some(only) = atoms.next() else { return false };
                    if atoms.next().is_some() { return false; }
                    (node, style) = only;
                }
                _ => return false,
            }
        }
    }
    let script = style.into_script();
    if !style.is_display()
        && (lower.is_some_and(|n| clapped(n, script.cramp())) || upper.is_some_and(|n| clapped(n, script)))
    {
        LimitPlacement::AboveBelow
    } else {
        LimitPlacement::Display
    }
}

fn class_of(n: &MathNode, style: MathStyle) -> Option<AtomKind> {
    let mut n = n;
    loop {
        match n {
            MathNode::Choice(branches) => n = &branches[style.choice_index()],
            MathNode::Atom(_, k) => return Some(*k),
            MathNode::Symbol(s) => return Some(symbol_class(s)),
            MathNode::Bmod => return Some(AtomKind::Bin),
            MathNode::Group(MathGroup::Normal | MathGroup::Bold, body) => n = body,
            MathNode::Group(MathGroup::Class(class, _), _) => return Some(*class),
            MathNode::Group(
                MathGroup::Mod | MathGroup::Clap | MathGroup::Smash | MathGroup::SmashTop | MathGroup::SmashBottom, _,
            )
            | MathNode::Rule(_) => return Some(AtomKind::Ord),
            MathNode::Group(MathGroup::Pmod | MathGroup::Pod, _) => return Some(AtomKind::Close),
            MathNode::ConfiguredOperator { .. }
            | MathNode::Operator(_, _)
            | MathNode::Sum(_, _)
            | MathNode::Product(_, _)
            | MathNode::Integral(_, _, _)
            | MathNode::Limit(_) => return Some(AtomKind::Op),
            MathNode::Fraction(_, _, _)
            | MathNode::Genfrac(_, _, _)
            | MathNode::Radical(_, _)
            | MathNode::Matrix(_, _, _)
            | MathNode::Substack(_)
            | MathNode::Delimited(_, _, _) => return Some(AtomKind::Inner),
            MathNode::Middle(_) => return None,
            MathNode::SizedDelim(_, _, k) => return Some(*k),
            MathNode::Superscript(b, _)
            | MathNode::Subscript(b, _)
            | MathNode::SubSup(b, _, _)
            | MathNode::Accent(b, _)
            | MathNode::OverUnder(b, _, _)
            | MathNode::CancelTo(_, b)
            | MathNode::Tag { body: b, .. }
            | MathNode::Intertext(b)
            | MathNode::Color(_, b)
            | MathNode::TextColor(_, b)
            | MathNode::ColorBox(_, b)
            | MathNode::FColorBox(_, _, b)
            | MathNode::Phantom(_, b) => n = b,
            MathNode::Text(_, _) | MathNode::Ref(_) => return Some(AtomKind::Ord),
            MathNode::Row(v) if v.len() == 1 => n = &v[0],
            MathNode::Row(_) => return Some(AtomKind::Ord),
            MathNode::Style(_)
            | MathNode::Space(_)
            | MathNode::Strut(_, _)
            | MathNode::Label(_)
            | MathNode::NoNumber
            | MathNode::Hline => return None,
        }
    }
}

// Declarations affect later atoms within this list and consume no box or spacing slot.
fn styled_atoms(
    items: &[MathNode],
    mut style: MathStyle,
) -> impl Iterator<Item = (&MathNode, MathStyle)> {
    // Splice the selected list into this row so that binary operators at a
    // branch boundary see their actual neighbours. Empty branches add no atom.
    let mut current = items.iter();
    let mut pending = Vec::new();
    std::iter::from_fn(move || loop {
        let Some(node) = current.next() else {
            current = pending.pop()?;
            continue;
        };
        match node {
            MathNode::Style(next) => style = *next,
            MathNode::Choice(_) => match selected(node, style) {
                MathNode::Row(branch) => {
                    pending.push(current.clone());
                    current = branch.iter();
                }
                atom => return Some((atom, style)),
            },
            _ => return Some((node, style)),
        }
    })
}

fn operator_glyph(name: &str) -> Option<char> {
    match name {
        "sum" => Some('∑'),
        "prod" => Some('∏'),
        "int" | "idotsint" => Some('∫'),
        "iint" => Some('∬'),
        "iiint" => Some('∭'),
        "iiiint" => Some('⨌'),
        "oint" => Some('∮'),
        "oiint" => Some('∯'),
        "oiiint" => Some('∰'),
        _ => single_glyph(name).filter(|ch| !ch.is_ascii_alphabetic()),
    }
}

fn single_glyph(name: &str) -> Option<char> {
    let e = lookup(name)?;
    let mut chars = e.glyph.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    }
}

/// TeX's math-mode glyph for a bare source character.
///
/// `-` in math mode is `\mathchar"2200`, the minus sign, not the text hyphen.
/// The atom keeps its class, so binary-operator spacing is unchanged; `-`
/// inside `\text{...}` arrives as [`MathNode::Text`] and is not mapped.
fn math_char(c: char) -> char {
    match c {
        '-' => '\u{2212}',
        other => other,
    }
}

/// TeX's default math-italic face for a variable letter.
///
/// Latin letters and lowercase Greek (with its variant forms) are drawn from
/// the Mathematical Italic block, as plain TeX's `\fam1` does. Uppercase
/// Greek, digits and everything else stay upright. Explicit font commands
/// (`\mathrm`, `\text`, ...) arrive as [`MathNode::Text`] and bypass this.
fn is_default_math_variable(c: char) -> bool {
    let lower_greek = ('\u{03B1}'..='\u{03C9}').contains(&c);

    c.is_ascii_alphabetic() || lower_greek || matches!(c, 'ϵ' | 'ϑ' | 'ϰ' | 'ϕ' | 'ϱ' | 'ϖ')
}

fn math_italic(c: char) -> char {
    if is_default_math_variable(c) {
        styled_char(c, TextStyle::It)
    } else {
        c
    }
}

// TeX appends a math-character italic correction when a bare variable
// participates directly in a row. Script attachment already owns the
// correction needed by scripted nuclei, so row packing must not add it
// again for Superscript/Subscript/SubSup nodes.
fn row_needs_math_italic_kern(node: &MathNode) -> bool {
    match node {
        MathNode::Atom(ch, class) => *class == AtomKind::Ord && is_default_math_variable(*ch),

        MathNode::Symbol(name) => {
            symbol_class(name) == AtomKind::Ord
                && symbol_char(name).ok().is_some_and(is_default_math_variable)
        }

        _ => false,
    }
}

fn symbol_char(name: &str) -> Result<char, Error> {
    single_glyph(name).ok_or_else(|| Error::Unsupported {
        what: format!("symbol \\{name}"),
    })
}

fn symbol_class(name: &str) -> AtomKind {
    symbol_atom_kind(name)
}

fn named_delim(n: &str) -> Result<char, Error> {
    let c = match n {
        "{" => '{',
        "}" => '}',
        "|" | "Vert" | "lVert" | "rVert" => '‖',
        "vert" | "lvert" | "rvert" => '|',
        "langle" => '⟨',
        "rangle" => '⟩',
        "lfloor" => '⌊',
        "rfloor" => '⌋',
        "lceil" => '⌈',
        "rceil" => '⌉',
        "backslash" => '\\',
        "uparrow" => '↑',
        "downarrow" => '↓',
        "Uparrow" => '⇑',
        "Downarrow" => '⇓',
        "updownarrow" => '↕',
        "Updownarrow" => '⇕',
        other => return symbol_char(other),
    };
    Ok(c)
}

fn matrix_delims(s: MatrixStyle) -> (Option<char>, Option<char>) {
    match s {
        MatrixStyle::Pmatrix => (Some('('), Some(')')),
        MatrixStyle::Bmatrix => (Some('['), Some(']')),
        MatrixStyle::Vmatrix => (Some('|'), Some('|')),
        MatrixStyle::VVmatrix => (Some('‖'), Some('‖')),
        MatrixStyle::BBmatrix => (Some('{'), Some('}')),
        MatrixStyle::Cases | MatrixStyle::Dcases => (Some('{'), None),
        MatrixStyle::Rcases | MatrixStyle::Drcases => (None, Some('}')),
        _ => (None, None),
    }
}
