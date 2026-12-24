//! Regression cases for the production formula pipeline. Check geometry as well as parsing.
use super::math_svg;
use latex_rust::{BoxContent, Dim, MathBox, MathFont, MathStyle, layout_with_em_size_pt, parse};
use std::sync::OnceLock;

fn svg(tex: &str, display: bool) -> String {
    let (svg, depth) = math_svg(tex, display, [0; 3]).unwrap_or_else(|e| panic!("{tex}: {e}"));
    assert!(depth.is_finite(), "{tex}");
    resvg::usvg::Tree::from_str(&svg, &Default::default()).unwrap_or_else(|e| panic!("{tex}: {e}"));
    svg
}

fn layout(tex: &str, style: MathStyle) -> MathBox {
    static FONT: OnceLock<MathFont> = OnceLock::new();
    let font = FONT.get_or_init(|| MathFont::stix_two_math().unwrap());
    let node = parse(tex).unwrap_or_else(|e| panic!("{tex}: {e}"));
    assert_eq!(node.clone(), node, "{tex}");
    let printed = node.to_latex();
    assert_eq!(parse(&printed).unwrap_or_else(|e| panic!("{printed}: {e}")), node, "{tex} → {printed}");
    layout_with_em_size_pt(&node, font, style, &Dim::from_i64(12)).unwrap()
}

#[test]
fn modular_arithmetic_keeps_script_spacing_and_math_arguments() {
    let original = r"c_t=[m_t+K_{t\bmod N}]_{26},\qquad m_t=[c_t-K_{t\bmod N}]_{26}.";
    let spaced = r"c_t=[m_t+K_{t\;\mathrm{mod}\;N}]_{26},\qquad m_t=[c_t-K_{t\;\mathrm{mod}\;N}]_{26}.";
    for display in [false, true] {
        assert_eq!(svg(original, display), svg(spaced, display));
        let gap = if display { "18mu" } else { "8mu" };
        let expected = format!(r"25\equiv35\mspace{{{gap}}}(\mathrm{{mod}}\mspace{{6mu}}10)");
        assert_eq!(svg(r"25\equiv35\pmod{10}", display), svg(&expected, display));
        assert_eq!(svg(r"x\pod{n_i}", display), svg(&format!(r"x\mspace{{{gap}}}(n_i)"), display));
    }
    for tex in [original, r"a\mod b", r"25\equiv35\pmod{10}", r"x\pod{\frac{1}{n_i}}"] {
        layout(tex, MathStyle::Text);
    }
    let width = |s| layout(s, MathStyle::Text).width.clone();
    assert_eq!(width(r"a\,\bmod b") - width(r"a\bmod b"), Dim::ratio(3, 18));
    assert_eq!(width(r"a\,+b") - width("a+b"), Dim::ratio(3, 18));
    assert!(parse(r"x\pmod").is_err());
}

#[test]
fn binomials_are_unruled_and_keep_the_requested_style() {
    let binom = r"\binom{5}{2}";
    for style in [MathStyle::Display, MathStyle::Text, MathStyle::Script, MathStyle::ScriptScript] {
        let stack = layout(binom, style);
        assert_eq!(stack, layout(r"{5\choose 2}", style));
        assert_eq!(stack, layout(r"\genfrac{(}{)}{0pt}{}{5}{2}", style));
        assert_eq!(layout(r"\dbinom{5}{2}", style), layout(binom, MathStyle::Display));
        assert_eq!(layout(r"\tbinom{5}{2}", style), layout(binom, MathStyle::Text));
        let explicit = layout(r"\genfrac{}{}{1.5pt}{}{a}{b}", style);
        let BoxContent::Overlap(parts) = &explicit.content else { panic!("fraction expected") };
        assert!(parts.iter().any(|p| matches!(p.content, BoxContent::Rule) && p.height == Dim::ratio(1, 8)));
    }
    for display in [true, false] {
        assert!(!svg(binom, display).contains("<rect"));
        assert!(svg(r"\left(\frac{5}{2}\right)", display).contains("<rect"));
    }
    assert_eq!(layout(r"\genfrac(){0pt}0{5}{2}", MathStyle::Text), layout(binom, MathStyle::Display));
    assert!(parse(r"\genfrac{}{}{1pt}{4}{1}{2}").is_err());
}

#[test]
fn continued_fraction_alignment_moves_only_the_numerator() {
    let parts = |tex| {
        let item = layout(tex, MathStyle::Display);
        let BoxContent::Overlap(parts) = &item.content else { panic!("fraction expected") };
        parts.clone()
    };
    let left = parts(r"\cfrac[l]{1}{12345}");
    let right = parts(r"\cfrac[r]{1}{12345}");
    assert_eq!(left[1..], right[1..]);
    assert_ne!(left[0], right[0]);
    assert_eq!(parts(r"\cfrac{1}{2}"), parts(r"\cfrac[c]{1}{2}"));
    assert_eq!(svg(r"\cfrac[l]{1}{2}", true), svg(r"\cfrac{1}{2}", true));
    assert!(parse(r"\cfrac[x]{1}{2}").is_err());
}

#[test]
fn math_spacing_uses_real_units_and_keeps_rules_visible() {
    for tex in [r"x\mspace{3mu}y", r"x\mkern3mu y", r"x\thinspace y"] {
        assert_eq!(svg(tex, false), svg(r"x\,y", false));
        layout(tex, MathStyle::Text);
    }
    for tex in [r"\negthinspace", r"\negmedspace", r"\space"] {
        let blank = svg(tex, false);
        assert!(!blank.contains("<path") && !blank.contains("<rect"));
    }
    let width = |tex| layout(tex, MathStyle::Text).width.clone();
    assert_eq!(width(r"x\enspace y") - width("xy"), Dim::ratio(1, 2));
    assert_eq!(width(r"x\hspace{1cm}y") - width("xy"), Dim::ratio(7227, 254 * 12));
    assert!(width(r"x\hspace{1ex}y") > width("xy"));
    assert_eq!(svg(r"10~\mathrm{kg}", false), svg(r"10\ \mathrm{kg}", false));
    assert!(svg(r"x\rule{1em}{0.4pt}y", false).contains("<rect"));
    assert!(parse(r"x\mspace{1pt}y").is_err());
    assert!(parse(r"x\mkern3m").is_err());
}

#[test]
fn math_classes_and_operator_spacing_survive_scripts() {
    let argmin = r"\operatorname*{arg\,min}_{x} f(x)";
    for display in [false, true] {
        assert_ne!(svg(argmin, display), svg(r"\operatorname*{arg,min}_{x} f(x)", display));
        assert_eq!(svg(argmin, display), svg(r"\mathop{\mathrm{arg}\,\mathrm{min}}_{x} f(x)", display));
        assert_eq!(svg(r"x\mathbin{+}y", display), svg("x+y", display));
        assert_eq!(svg(r"x\mathrel{=}y", display), svg("x=y", display));
    }
    layout(argmin, MathStyle::Text);
    layout(r"x_{\mathop{f}\limits}", MathStyle::Text);
    layout(r"x^{\operatorname{arg\,min}}", MathStyle::Text);
    assert_eq!(svg(r"\mathbf{x\pmod{n}}", true), svg(r"\mathbf{x}\pmod{\mathbf{n}}", true));
    assert_ne!(svg(r"\mathbf{v_{\mathrm{in}}}", false), svg(r"\mathbf{v_{in}}", false));
    layout(r"\mathop{f}\limits_{a}^{b}", MathStyle::Text);
    layout(r"\bigodot\limits_{i=1}^n A_i", MathStyle::Display);
}

#[test]
fn aligned_positions_and_row_skips_affect_only_vertical_geometry() {
    let render = |s| layout(s, MathStyle::Display);
    let top = render(r"\begin{aligned}[t]a&=1\\b&=2\end{aligned}");
    let bottom = render(r"\begin{aligned}[b]a&=1\\b&=2\end{aligned}");
    let spaced = render(r"\begin{aligned}[t]a&=1\\[6pt]b&=2\end{aligned}");
    assert_eq!(top.width, bottom.width);
    assert_eq!(top.width, spaced.width);
    assert_eq!(top.height, spaced.height);
    assert!(bottom.height > top.height);
    assert_eq!(&spaced.depth - &top.depth, Dim::ratio(1, 2));
    let array = render(r"\begin{array}{*{2}{c}}a&b\end{array}");
    assert_eq!(array, render(r"\begin{array}{cc}a&b\end{array}"));
    assert!(array.width > render(r"\begin{array}{c@{}c}a&b\end{array}").width);
    assert_eq!(
        render(r"\begin{array}{c}\sum_i x_i\end{array}"),
        render(r"\begin{array}{c}\textstyle\sum_i x_i\end{array}"),
    );
    let rows = vec!["a"; 33].join(r"\\");
    let wide = format!(r"\begin{{array}}{{*{{1024}}{{c}}}}{rows}\end{{array}}");
    assert!(parse(&wide).is_ok());
    assert!(parse(&wide.repeat(2)).is_err());
    for invalid in [
        r"\begin{aligned}[z]x\end{aligned}",
        r"\begin{aligned}x\\[3zz]y\end{aligned}",
        r"\begin{array}{*{9999}{*{9999}{c}}}a\end{array}",
        r"\begin{alignedat}{1}a&=1&b&=2\end{alignedat}",
    ] {
        assert!(parse(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn starred_equations_suppress_automatic_numbers_and_small_matrices_shrink() {
    for name in ["equation", "align", "alignat", "gather", "multline"] {
        let pairs = if name == "alignat" { "{1}" } else { "" };
        let equation = |suffix| {
            let tex = format!(r"\begin{{{name}{suffix}}}{pairs}x=1\end{{{name}{suffix}}}");
            layout(&tex, MathStyle::Display)
        };
        assert!(equation("").width > equation("*").width, "{name}");
    }
    assert_eq!(svg(r"\begin{align*}a&=1\end{align*}", true), svg("a=1", true));
    let tagged = layout(r"\begin{multline*}a\\a\tag{3}\end{multline*}", MathStyle::Display);
    let BoxContent::VList(lines) = &tagged.content else { panic!("multline expected") };
    assert!(lines.last().unwrap().width > lines[0].width);
    let small = layout(r"\begin{smallmatrix}a&b\\c&d\end{smallmatrix}", MathStyle::Text);
    let normal = layout(r"\begin{matrix}a&b\\c&d\end{matrix}", MathStyle::Text);
    assert!(small.width < normal.width);
    for tex in [
        r"\begin{gathered}x\\[1ex]y\end{gathered}",
        r"\begin{alignedat}[b]{2}a&=1&b&=2\end{alignedat}",
        r"\begin{pmatrix*}[r]1&2\\3&4\end{pmatrix*}",
        r"\begin{dcases}x&y\\a&b\end{dcases}",
        r"\begin{rcases}x&y\\a&b\end{rcases}",
        r"\sum_{\begin{subarray}{l}i>0\\j>0\end{subarray}}x_i",
    ] {
        layout(tex, MathStyle::Text);
        assert!(svg(tex, true).contains("<path"), "{tex}");
    }
}

#[test]
fn smash_preserves_ink_and_changes_only_surrounding_layout() {
    assert_eq!(svg(r"\smash{A}", false), svg("A", false));
    let normal = layout(r"\left(\frac{a}{b}\right)", MathStyle::Display);
    let compact = layout(r"\left(\smash{\frac{a}{b}}\right)", MathStyle::Display);
    assert!(compact.width < normal.width);
    assert!(compact.height >= layout(r"\frac{a}{b}", MathStyle::Display).height);
    layout(r"\sqrt{\smash[b]{y}}", MathStyle::Text);
}

#[test]
fn middle_and_outer_bars_share_a_height() {
    let tex = r"\left|a\middle|\frac{a}{b}\middle|b\right|";
    let tree = layout(tex, MathStyle::Display);
    let mut nodes = vec![&tree];
    let mut bars = vec![];
    while let Some(node) = nodes.pop() {
        match &node.content {
            BoxContent::Rule if node.height > Dim::ratio(1, 2) => bars.push((&node.height, &node.depth)),
            BoxContent::HList(v) | BoxContent::VList(v) | BoxContent::Overlap(v) => nodes.extend(v),
            _ => {}
        }
    }
    assert_eq!(bars.len(), 4);
    assert!(bars.iter().all(|size| size == &bars[0]));
    for tex in [
        r"\left\lbrace x\middle|x>0\right\rbrace",
        r"\left\lbrack x\right\rbrack",
        r"\left\lgroup x\right\rgroup",
        r"\llbracket x\rrbracket",
        r"A\supsetneq B",
        r"S\coloneqq\left\{x\middle|x>0\right\}",
    ] {
        layout(tex, MathStyle::Text);
        assert!(svg(tex, false).contains("<path"), "{tex}");
    }
    for invalid in [r"\middle|", r"\left(x\middle|", r"\left({x\middle|y}\right)"] {
        assert!(parse(invalid).is_err(), "{invalid}");
    }
}
