//! Input trim run before tokenization.
//!
//! Before 3.0.0 this module also rewrote the input string (`{a \over b}` →
//! `\frac`, `{\rm x}` → `\mathrm`, `{ (}` → `(`, `\mbox` → `\text`). Those
//! rewrites could match bytes inside text bodies and escapes, so they are now
//! token rules in `group_rules` and the command table (spec 3.1).

/// Normalize raw math input for the tokenizer: trim the surrounding
/// whitespace, keeping the space of a trailing control space `\ `.
///
/// # Examples
///
/// ```
/// use latex_rust::preprocess;
///
/// assert_eq!(preprocess("  {a \\over b} "), r"{a \over b}");
/// assert_eq!(preprocess(r" x\ "), r"x\ ");
/// ```
#[must_use]
pub fn preprocess(raw_input: &str) -> String {
    // `str::trim` would delete the space in a trailing `\ `, and the tokenizer
    // would then see a stray backslash. `trim_math` keeps that one space.
    trim_math(raw_input).to_string()
}

/// Trim outer whitespace without removing a final TeX control space.
///
/// After an odd run of backslashes, the first ASCII whitespace character
/// completes a command. After an even run the row break is already complete.
#[must_use]
pub fn trim_math(input: &str) -> &str {
    let body = input.trim_start();
    let kept = body.trim_end();
    if body[kept.len()..].starts_with(is_control_space) && ends_with_odd_backslash(kept) {
        &body[..kept.len() + 1]
    } else {
        kept
    }
}

pub(super) fn is_control_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}')
}

fn ends_with_odd_backslash(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut n = 0usize;
    while n < bytes.len() && bytes[bytes.len() - 1 - n] == b'\\' {
        n += 1;
    }
    n % 2 == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_period_kept() {
        assert_eq!(preprocess("x^2."), "x^2.");
    }

    #[test]
    fn rewrites_are_gone() {
        for s in [
            r"{a \over b}",
            r"{n \choose k}",
            r"{\rm x}",
            r"{ (}",
            r"{[}",
            r"\mbox{x}",
            r"\left(\frac{1}{2}\right)",
            r"\tfrac{a}{b}",
            r"a\,b",
        ] {
            assert_eq!(preprocess(s), s);
        }
    }

    #[test]
    fn control_space_survives_trim() {
        assert_eq!(preprocess(r"\ "), r"\ ");
        assert_eq!(preprocess(r"  \   "), r"\ ");
        assert_eq!(preprocess("\\ %@QJXi"), "\\ %@QJXi");
        assert_eq!(preprocess(r"\\ "), r"\\");
        assert_eq!(preprocess(r"\\\ "), r"\\\ ");
    }

    #[test]
    fn empty() {
        assert_eq!(preprocess("   "), "");
        assert!(matches!(
            crate::parse(""),
            Err(crate::ParseError::Malformed(_))
        ));
        assert!(matches!(
            crate::parse("   "),
            Err(crate::ParseError::Malformed(_))
        ));
    }
}
