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
fn math_control_space_normalizes_indentation_without_changing_matrix_rows() {
    for space in [" ", "\t", "\n", "\r\n", "\r", "\n  ", "\u{b}", "\u{c}"] {
        assert_eq!(parse(&format!("x\\{space}y")).unwrap(), parse(r"x\ y").unwrap());
        assert_eq!(parse(&format!("\\text{{x\\{space}y}}")).unwrap(), parse(r"\text{x\ y}").unwrap());
    }
    assert!(parse("x\\").is_err());
    assert_eq!(parse("\\begin{matrix}a&b\\\\\n c&d\\end{matrix}").unwrap(),
        parse(r"\begin{matrix}a&b\\c&d\end{matrix}").unwrap());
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
fn mathclap_centers_its_body_without_widening_limits() {
    for style in [MathStyle::Display, MathStyle::Text, MathStyle::Script] {
        let body = layout("xy", style);
        let compact = layout(r"\mathclap{xy}", style);
        assert_eq!(compact.width, Dim::zero());
        assert_eq!(compact.height, body.height);
        assert_eq!(compact.depth, body.depth);
        let BoxContent::HList(parts) = &compact.content else { panic!("expected centered body") };
        assert_eq!(parts[0].width, -(&body.width / &Dim::from_i64(2)));
        assert_eq!(parts[1], body);
        assert_eq!(layout(r"a\mathclap{xy}b", style).width, layout("ab", style).width);
    }
    let sum = r"\sum_{\mathclap{1\leq i\leq n}}x_i";
    let regular = r"\sum_{1\leq i\leq n}x_i";
    assert!(layout(sum, MathStyle::Display).width < layout(regular, MathStyle::Display).width);
    assert_eq!(svg(sum, true).matches("<path").count(), svg(regular, true).matches("<path").count());
    assert!(parse(r"\mathclap").is_err());
}

#[test]
fn inline_sums_stack_zero_width_limits_without_changing_the_local_style() {
    let sum = r"\sum_{\mathclap{1\leq i\leq n}} x_i";
    let stacked = r"\sum\limits_{\mathclap{1\leq i\leq n}} x_i";
    let side = r"\sum\nolimits_{\mathclap{1\leq i\leq n}} x_i";
    for style in [MathStyle::Text, MathStyle::TextCramped, MathStyle::Script, MathStyle::ScriptScript] {
        let auto = layout(sum, style);
        assert_eq!(auto, layout(stacked, style), "{style:?}");
        assert!(auto.depth > layout(side, style).depth, "{style:?}");
    }
    for formula in [
        sum, r"\sum^{\mathclap{n\to\infty}}_{i=1}x_i",
        r"\sum_{\mathclap{i<j}}^{\mathclap{n\to\infty}} x_i",
        r"\bm{\sum}_{\mathclap{1\leq i\leq n}} x_i",
        r"\sum_{\bm{\mathclap{i<j}}}x_i", r"\sum_{\mathchoice{a}{b}{\mathclap{i<j}}{d}}x_i",
        r"\bm{\theta}^*=\argmin_{\bm{\theta}}\sum_{\mathclap{1\leq i\leq n}}(y_i-\bm{x}_i^\top\bm{\theta})^2",
    ] {
        let explicit = formula.replace(r"\sum", r"\sum\limits");
        for display in [false, true] {
            assert_eq!(svg(formula, display), svg(&explicit, display), "{formula}");
        }
    }
}

#[test]
fn inline_sum_placement_respects_explicit_modifiers_and_other_scripts() {
    for op in [r"\sum", r"\bm{\sum}"] {
        let script = r"_{\mathclap{1\leq i\leq n}}";
        let side = format!(r"{op}\nolimits{script}");
        let by_style = format!(r"{op}\displaylimits{script}");
        let stacked = format!(r"{op}\limits{script}");
        assert_eq!(svg(&by_style, false), svg(&side, false));
        assert_eq!(svg(&by_style, true), svg(&stacked, true));
        assert_eq!(svg(&format!(r"{op}\limits{script}\nolimits"), false), svg(&side, false));
        assert_ne!(svg(&side, false), svg(&stacked, false));
    }
    for script in [r"_i^n", r"_{i+\mathclap{j}}", r"_{\mathchoice{\mathclap{a}}{b}{i}{j}}"] {
        assert_eq!(svg(&format!(r"\sum{script}"), false), svg(&format!(r"\sum\nolimits{script}"), false));
    }
    for op in [r"\prod", r"\int", r"\argmax", r"\operatorname*{sum}"] {
        let script = r"_{\mathclap{i<j}}";
        assert_eq!(svg(&format!("{op}{script}"), false), svg(&format!(r"{op}\nolimits{script}"), false));
    }
}

#[test]
fn math_svg_keeps_overhanging_ink_inside_the_viewport() {
    for tex in [
        r"\sum_{\mathclap{1\leq i\leq n}}x_i", r"\mathclap{x}", r"\mathclap{x}+y",
        r"a+\mathclap{f}", r"\mathclap{\frac{12}{3}}", r"\mathclap{\rule{1em}{1pt}}",
        r"\bm{AB}", r"\bm{xyzABC}", r"\bm{\sum}", r"\bm{\times}",
    ] {
        for display in [false, true] {
            let tree = resvg::usvg::Tree::from_str(&svg(tex, display), &Default::default()).unwrap();
            let ink = tree.root().abs_stroke_bounding_box();
            assert!(ink.left() >= -0.001 && ink.right() <= tree.size().width() + 0.001,
                "{tex} display={display} {ink:?} {:?}", tree.size());
        }
    }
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

#[test]
fn mathchoice_uses_the_local_style_and_only_renders_the_selected_list() {
    let choice = r"\mathchoice{D}{T}{S}{SS}";
    for (style, expected) in [
        (MathStyle::Display, "D"),
        (MathStyle::Text, "T"),
        (MathStyle::Script, "S"),
        (MathStyle::ScriptScript, "SS"),
    ] {
        for local in [style, style.cramp()] {
            assert_eq!(layout(choice, local), layout(expected, local));
        }
    }
    for display in [false, true] {
        let (outer, fraction) = if display { ("D", "T") } else { ("T", "S") };
        assert_eq!(svg(choice, display), svg(outer, display));
        assert_eq!(svg(&format!(r"\frac{{{choice}}}{{{choice}}}"), display),
            svg(&format!(r"\frac{{{fraction}}}{{{fraction}}}"), display));
        assert_eq!(svg(&format!("x_{{a_{{{choice}}}}}"), display), svg("x_{a_{SS}}", display));
        assert_eq!(svg(&format!(r"\scriptstyle {choice}"), display), svg(r"\scriptstyle S", display));
        assert_eq!(svg(r"a\mathchoice{+b}{+b}{c}{}d", display), svg("a+bd", display));
        assert_eq!(svg(r"a\mathchoice{}{}{x}{y}+b", display), svg("a+b", display));
        assert_eq!(svg(r"\mathbf{\mathchoice{x}{x}{}{}}", display), svg(r"\mathbf{x}", display));
    }
    let branch = r"\mathchoice{\sum}{\prod}{x}{y}_i^n";
    assert_eq!(svg(branch, true), svg(r"\sum_i^n", true));
    assert_eq!(svg(branch, false), svg(r"\prod_i^n", false));
    assert_eq!(svg(r"\mathchoice{D}{\ref{unused}}{}{}", true), svg("D", true));
    layout(r"\mathchoice{\color{red}x}{\mathchoice{a}{b}{c}{d}}{+x}{}", MathStyle::Text);
    assert!(parse(r"\mathchoice{D}{T}{S}").is_err());
    assert!(parse(r"\mathchoice{D}T{S}{SS}").is_err());
}

#[test]
fn determinant_bars_follow_the_height_of_the_matrix() {
    let span = |tex: &str, expected_count: usize| {
        let tree = layout(tex, MathStyle::Display);
        let mut nodes = vec![&tree];
        let mut heights = Vec::new();
        while let Some(node) = nodes.pop() {
            match &node.content {
                // Matrix rows also have zero-width struts.
                BoxContent::Rule if node.width > Dim::zero() => heights.push(&node.height + &node.depth),
                BoxContent::HList(v) | BoxContent::VList(v) | BoxContent::Overlap(v) => nodes.extend(v),
                _ => {}
            }
        }
        assert_eq!(heights.len(), expected_count, "{tex}");
        assert!(heights.iter().all(|height| height == &heights[0]));
        assert!(heights[0] >= (&tree.height + &tree.depth) * Dim::ratio(9, 10));
        heights.remove(0)
    };
    let short = span(r"\begin{vmatrix}a&b\\c&d\end{vmatrix}", 2);
    let tall = span(r"\begin{vmatrix}a&b&c\\d&e&f\\g&h&i\end{vmatrix}", 2);
    assert!(tall > short);
    assert_eq!(span(r"\begin{Vmatrix}a&b&c\\d&e&f\\g&h&i\end{Vmatrix}", 4), tall);
    for display in [false, true] {
        assert_eq!(svg(r"\left\lVert\frac{a}{b}\right\rVert", display),
            svg(r"\left\|\frac{a}{b}\right\|", display));
    }
}

#[test]
fn integrals_keep_their_glyphs_and_script_bounds() {
    for (cmd, ch) in [(r"\iiiint", '⨌'), (r"\oiiint", '∰')] {
        for style in [MathStyle::Display, MathStyle::Text] {
            let op = layout(cmd, style);
            let glyph = match &op.content {
                BoxContent::HList(parts) if parts.len() == 1 => &parts[0],
                _ => &op,
            };
            assert!(matches!(glyph.content, BoxContent::Glyph { ch: actual, .. } if actual == ch));
        }
        assert!(layout(cmd, MathStyle::Display).height > layout(cmd, MathStyle::Text).height);
    }
    assert_eq!(svg(r"\idotsint", true).matches("<path ").count(), 3);
    assert_eq!(svg(r"\idotsint", false).matches("<path ").count(), 5);
    for cmd in [r"\int", r"\iint", r"\iiint", r"\iiiint", r"\oint", r"\oiint", r"\oiiint", r"\idotsint"] {
        for style in [MathStyle::Text, MathStyle::Display, MathStyle::Script] {
            let op = |tail: &str| layout(&format!("{cmd}{tail}"), style);
            assert!(op("_i").width >= op("").width, "{cmd}");
            assert_eq!(op("_0^1"), op(r"\nolimits_0^1"));
            let stacked = op(r"\limits_0^1");
            assert_eq!(stacked, op(r"_0\limits^1"));
            assert!(stacked.depth > op("_0^1").depth, "{cmd}");
            assert!(stacked.height > op("_0^1").height, "{cmd}");
        }
    }
}

#[test]
fn compound_limits_follow_local_styles_and_keep_the_thin_space() {
    for (cmd, split) in [
        (r"\liminf", r"lim\,inf"), (r"\limsup", r"lim\,sup"),
        (r"\injlim", r"inj\,lim"), (r"\projlim", r"proj\,lim"),
        (r"\argmax", r"arg\,max"), (r"\argmin", r"arg\,min"),
    ] {
        for display in [true, false] {
            let named = format!(r"\operatorname*{{{split}}}");
            assert_eq!(svg(&format!("{cmd}_n"), display), svg(&format!("{named}_n"), display));
            assert_eq!(svg(&format!("x_{{{cmd}_n}}"), display), svg(&format!("x_{{{named}_n}}"), display));
        }
    }
    for cmd in [
        r"\sum", r"\prod", r"\lim", r"\injlim", r"\projlim", r"\liminf", r"\bigodot", r"\argmax", r"\argmin",
    ] {
        let automatic = format!("{cmd}_i^n");
        let above = format!(r"{cmd}\limits_i^n");
        let beside = format!(r"{cmd}\nolimits_i^n");
        assert_eq!(layout(&automatic, MathStyle::Display), layout(&above, MathStyle::Display));
        assert_eq!(layout(&automatic, MathStyle::Text), layout(&beside, MathStyle::Text));
        assert_eq!(svg(&format!(r"\frac{{{automatic}}}{{x}}"), true), svg(&format!(r"\frac{{{beside}}}{{x}}"), true));
    }
    assert_ne!(svg(r"\injlim", true), svg(r"\operatorname{injlim}", true));
    assert_ne!(svg(r"\argmax", true), svg(r"\operatorname{argmax}", true));
}

#[test]
fn array_rules_clear_the_ink_and_extend_through_row_spacing() {
    let rows = |tex: &str| {
        let array = layout(tex, MathStyle::Display);
        let BoxContent::HList(wrapper) = &array.content else { panic!("array expected") };
        let BoxContent::VList(rows) = &wrapper[0].content else { panic!("stack expected") };
        rows.clone()
    };
    let rule = |row: &MathBox| {
        let BoxContent::HList(parts) = &row.content else { panic!("data row expected") };
        let line = parts.iter().find(|part| matches!(part.content, BoxContent::Rule) && !part.width.is_zero()).unwrap();
        assert_eq!(line.height, row.height);
        assert_eq!(line.depth, row.depth);
        line.clone()
    };
    let sample = r"\begin{array}{c|c}a&b\\\hline c&d\end{array}";
    let ruled = rows(sample);
    assert_eq!(ruled.len(), 3);
    assert!(matches!(ruled[1].content, BoxContent::Rule));
    assert!(rule(&ruled[0]).depth > layout("a", MathStyle::Text).depth);
    assert!(rule(&ruled[2]).height > layout("d", MathStyle::Text).height);
    assert_eq!(svg(sample, true).matches("<rect ").count(), 3);

    let normal = rows(r"\begin{array}{c|c}1&2\\3&4\end{array}");
    let spaced = rows(r"\begin{array}{c|c}1&2\\[6pt]3&4\end{array}");
    assert_eq!((normal.len(), spaced.len()), (2, 2));
    assert_eq!(&rule(&normal[0]).depth + &rule(&normal[1]).height, Dim::one());
    assert_eq!(&rule(&spaced[0]).depth - &rule(&normal[0]).depth, Dim::ratio(1, 2));
    assert_eq!(normal[1], spaced[1]);
    let tight = layout(r"\begin{array}{c|c}1&2\\[-1pt]3&4\end{array}", MathStyle::Display);
    assert_eq!(&tight.height + &tight.depth, Dim::ratio(23, 12));
}

#[test]
fn extensible_arrows_follow_the_wider_label_and_keep_relation_spacing() {
    let render = |tex: &str| layout(tex, MathStyle::Display);
    for (name, heads) in [("xrightarrow", 1), ("xleftarrow", 1), ("xleftrightarrow", 2)] {
        let short = render(&format!(r"\{name}{{x}}"));
        let upper = render(&format!(r"\{name}[i]{{abcdefghijk}}"));
        let lower = render(&format!(r"\{name}[abcdefghijk]{{i}}"));
        assert!(upper.width > short.width);
        assert_eq!(upper.width, lower.width);
        for arrow in [&upper, &lower] {
            let BoxContent::Overlap(stack) = &arrow.content else { panic!("{name}") };
            assert_eq!(stack.len(), 3);
            assert!(stack[1].shift > Dim::zero() && stack[2].shift < Dim::zero());
            let BoxContent::HList(parts) = &stack[0].content else { panic!("{name}") };
            assert_eq!(parts.iter().filter(|p| matches!(p.content, BoxContent::Glyph { .. })).count(), heads);
            assert!(parts.iter().any(|p| matches!(p.content, BoxContent::Rule) && p.width > short.width));
        }
        let expr = format!(r"A\{name}[i]{{f}}B");
        assert_eq!(svg(&expr, true), svg(&format!(r"A\mathrel{{\{name}[i]{{f}}}}B"), true));
    }
    assert_eq!(svg(r"a\overset{!}{=}b", false), svg(r"a\mathrel{\overset{!}{=}}b", false));
    assert!(parse(r"\xleftrightarrow[x]").is_err());
    assert!(parse(r"\xleftrightarrow[x{y}").is_err());
}

#[test]
fn long_braces_and_vectors_cover_their_body_without_repeated_tiles() {
    let text = "x".repeat(128);
    for cmd in ["overbrace", "underbrace", "overrightarrow", "underleftrightarrow"] {
        let tex = format!(r"\{cmd}{{{text}}}");
        let result = layout(&tex, MathStyle::Script);
        let BoxContent::Overlap(parts) = &result.content else { panic!("{cmd}") };
        assert_eq!(parts[0].width, parts[1].width);
        let BoxContent::HList(pieces) = &parts[1].content else { panic!("{cmd}") };
        let count = pieces.iter().filter(|item| matches!(item.content, BoxContent::Rule)).count();
        assert_eq!(count, if cmd.ends_with("brace") { 2 } else { 1 });
        assert!(pieces.len() <= 9);
    }
}

#[test]
fn bm_uses_bold_math_glyphs_and_preserves_scripts() {
    for display in [false, true] {
        for body in [r"x_i\alpha", r"\nabla f", "AB123", r"\vec{v}", r"\theta_{\mathrm{in}}"] {
            let bold = format!(r"\bm{{{body}}}");
            assert_eq!(svg(&bold, display), svg(&format!(r"\boldsymbol{{{body}}}"), display));
            assert_ne!(svg(&bold, display), svg(body, display));
        }
        assert_ne!(svg(r"\bm{x}", display), svg(r"\mathbf{x}", display));
    }
    layout(r"\bm{x_i+\alpha}", MathStyle::Text);
    assert!(parse(r"\bm").is_err());
}

#[test]
fn bm_thickens_symbols_once_and_preserves_operator_spacing() {
    for symbol in ["+", "=", r"\times", r"\leq", r"\infty", r"\sum"] {
        let bold = format!(r"\bm{{{symbol}}}");
        let nested = format!(r"\bm{{{bold}}}");
        for display in [false, true] {
            let rendered = svg(&bold, display);
            assert!(rendered.contains("stroke-width="), "{symbol}");
            assert_eq!(rendered, svg(&nested, display), "{symbol}");
            assert_ne!(rendered, svg(symbol, display));
        }
        let width = |op: &str| layout(&format!("a{op} b"), MathStyle::Text).width.clone();
        assert_eq!(width(&bold), width(symbol), "{symbol}");
    }
    assert_eq!(svg(r"\bm{x+y}+z", true).matches("stroke-width=").count(), 1);
    assert_eq!(svg(r"\bm{\mathnormal{xyz}}", true), svg("xyz", true));
    assert_eq!(svg(r"\bm{\not=}", true), svg(r"\bm{\neq}", true));
    assert_eq!(svg(r"\bm{\not\in}", true), svg(r"\bm{\notin}", true));
    assert_ne!(svg(r"\bm{\argmax}_x", true), svg(r"\argmax_x", true));
    let sum = r"\bm{\sum}_{i=1}^{n}";
    let stacked = r"\bm{\sum}\limits_{i=1}^{n}";
    assert_eq!(layout(sum, MathStyle::Display), layout(stacked, MathStyle::Display));
    assert!(layout(sum, MathStyle::Text).height < layout(stacked, MathStyle::Text).height);
    for op in [r"\int", r"\sum"] {
        let plain = layout(&format!(r"{op}\nolimits_0^1"), MathStyle::Display);
        let bold = layout(&format!(r"\bm{{{op}}}\nolimits_0^1"), MathStyle::Display);
        assert!(bold.height >= plain.height && bold.depth >= plain.depth, "{op}");
    }
}

#[test]
fn math_fonts_preserve_text_spaces_and_nested_styles() {
    for command in ["textbf", "textit", "textrm", "textsf", "texttt", "textnormal"] {
        let spaced = format!(r"\{command}{{if true}}");
        let joined = format!(r"\{command}{{iftrue}}");
        let nested = format!(r"\text{{{spaced}}}");
        assert_eq!(svg(&spaced, false), svg(&nested, false), "{command}");
        assert!(layout(&spaced, MathStyle::Text).width > layout(&joined, MathStyle::Text).width);
    }
    let width = |tex| layout(tex, MathStyle::Text).width.clone();
    assert_eq!(width(r"\textbf{a\,b}") - width(r"\textbf{ab}"), Dim::ratio(3, 18));
    for (tex, expected) in [
        (r"\bf xy+\rm z", r"\mathbf{xy}+\mathrm{z}"),
        (r"\begin{matrix}\bf x&y\end{matrix}", r"\begin{matrix}\mathbf{x}&y\end{matrix}"),
        (r"\frak{g}", r"\mathfrak{g}"),
        (r"\mathbf{\mathnormal{ABC}}", "ABC"),
        (r"\mathbf{\textnormal{if true}}", r"\text{if true}"),
        (r"\textbf{\textit{a}}", r"\boldsymbol{a}"),
        (r"\mathbf{v_{\mathrm{in}}}", r"\mathbf{v}_{\mathrm{in}}"),
        (r"\textbf{if $x>0$ then}", r"\text{\textbf{if $x>0$ then}}"),
    ] {
        layout(tex, MathStyle::Text);
        assert_eq!(svg(tex, false), svg(expected, false), "{tex}");
    }
    for name in ["Gamma", "Delta", "Theta", "Lambda", "Xi", "Pi", "Sigma", "Upsilon", "Phi", "Psi", "Omega"] {
        let var = format!(r"\var{name}");
        let upright = format!(r"\{name}");
        layout(&var, MathStyle::Display);
        assert_eq!(svg(&var, true), svg(&format!(r"\mathit{{{upright}}}"), true), "{name}");
        assert_ne!(svg(&var, true), svg(&upright, true), "{name}");
    }
    assert!(parse(r"\textbf{broken").is_err());
    assert!(parse(r"\textnormal{\unknown}").is_err());
}

#[test]
fn legacy_math_in_text_fonts_and_grouped_choices_keep_their_scope() {
    for (source, expected) in [
        (r"\textbf{x_i}", r"\mathbf{x_i}"),
        (r"\textit{\alpha}", r"\mathit{\alpha}"),
        (r"\mathchoice{\bf a}{\rm b}{c}{d}", r"\mathbf{a}"),
        (r"\mathchoice{1\over 2}{\rm b}{[}{]}", r"\frac{1}{2}"),
    ] {
        layout(source, MathStyle::Display);
        assert_eq!(svg(source, true), svg(expected, true), "{source}");
    }
    assert!(parse(r"\textbf{\unknown}").is_err());
    assert!(parse(r"\textnormal{x_i}").is_err());
    assert!(parse(r"\textbf{if $x_1}").is_err());
}

#[test]
fn negated_relations_center_the_slash_and_preserve_spacing() {
    for (overlay, symbol) in [
        (r"x\not=y", r"x\ne y"),
        (r"x\not\in S", r"x\notin S"),
        (r"x\not\subset S", r"x\nsubset S"),
        (r"\not\exists x", r"\nexists x"),
    ] {
        for display in [true, false] {
            assert_eq!(svg(overlay, display), svg(symbol, display), "{overlay}");
        }
    }
    let mark = layout(r"\not\sim", MathStyle::Display);
    let BoxContent::Overlap(layers) = &mark.content else { panic!("overlay expected") };
    let BoxContent::HList(slash) = &layers[1].content else { panic!("slash offset expected") };
    // STIX draws the zero-advance combining slash to the left of its origin.
    assert!(slash[0].width > &mark.width / Dim::from_i64(2));
    assert!(slash[0].width < mark.width);
}

#[test]
fn radical_degree_clears_the_short_surd_hook() {
    // Top of the left hook in the two bundled STIX outlines, in font units.
    for (tex, hook) in [(r"\sqrt[3]{x^2+1}", 417), (r"\sqrt[3]{\frac{a}{b}}", 807)] {
        let root = layout(tex, MathStyle::Display);
        let BoxContent::HList(parts) = &root.content else { panic!("radical expected") };
        assert_eq!(parts.len(), 5);
        let degree = &parts[1];
        let surd = &parts[3];
        assert!(&degree.width + &parts[2].width >= Dim::zero());
        let bottom = &degree.shift - &degree.depth - &surd.shift;
        // Leave at least half a 68-unit rule between the hook and the degree.
        assert!(bottom >= Dim::ratio(hook + 34, 1000), "{tex}");
    }
}
