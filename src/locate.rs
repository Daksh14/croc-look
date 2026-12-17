//! Finds items (trait impls, structs, functions) in macro-expanded code.
//!
//! This works on token trees rather than a full syntax tree, so it keeps working on
//! whatever `-Zunpretty=expanded` prints, even where that isn't valid Rust.

use proc_macro2::{Delimiter, Group, Spacing, TokenStream, TokenTree};

/// Narrows a search down to `impl` blocks, by the trait they implement and the type they
/// are for. Both are matched against the end of the path as written in the impl, so
/// `Debug` and `fmt::Debug` both match `impl ::core::fmt::Debug for ...`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ImplFilter<'a> {
    /// The trait implemented, e.g. `Debug`.
    pub trait_name: Option<&'a str>,
    /// The type the impl is for, e.g. `Foo`.
    pub impl_for: Option<&'a str>,
}

impl ImplFilter<'_> {
    const fn is_empty(&self) -> bool {
        self.trait_name.is_none() && self.impl_for.is_none()
    }

    fn matches(&self, header: &ImplHeader) -> bool {
        let trait_matches = match (self.trait_name, header.trait_path) {
            (None, _) => true,
            (Some(name), Some(path)) => path_matches(path, name),
            // inherent impl
            (Some(_), None) => false,
        };

        trait_matches
            && self
                .impl_for
                .is_none_or(|ty| path_matches(header.self_ty, ty))
    }
}

/// The first `impl` block that `filter` matches, with its attributes.
pub fn loc_impl(code: TokenStream, filter: ImplFilter) -> Option<String> {
    find_map(code, &mut |tokens, at| {
        let header = parse_impl(tokens, at)?;
        filter
            .matches(&header)
            .then(|| render(&tokens[item_start(tokens, at)..=header.end]))
    })
}

/// The first `fn name`. If `filter` is not empty, only functions inside the `impl` blocks
/// it matches are looked at, e.g. `fn fmt` in `impl Debug for Foo`.
pub fn loc_function(name: &str, code: TokenStream, filter: ImplFilter) -> Option<String> {
    if filter.is_empty() {
        return find_fn(name, code);
    }

    find_map(code, &mut |tokens, at| {
        let header = parse_impl(tokens, at)?;
        if !filter.matches(&header) {
            return None;
        }

        // prefer a method of the impl itself over a fn nested in some method's body
        let body: Vec<TokenTree> = header.body.stream().into_iter().collect();
        (0..body.len())
            .find_map(|i| parse_fn(&body, i, name))
            .map(|(start, end)| render(&body[start..=end]))
            .or_else(|| find_fn(name, header.body.stream()))
    })
}

/// The first `struct name`, with its attributes.
pub fn loc_struct(name: &str, code: TokenStream) -> Option<String> {
    find_map(code, &mut |tokens, at| {
        if !is_ident(&tokens[at], "struct")
            || !tokens.get(at + 1).is_some_and(|t| is_ident(t, name))
        {
            return None;
        }

        top_level(tokens, at + 2)
            .find_map(|(i, token)| match token {
                // `struct Foo { .. }`
                TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => Some(i),
                // `struct Foo;` and `struct Foo(..);`
                TokenTree::Punct(p) if p.as_char() == ';' => Some(i),
                _ => None,
            })
            .map(|end| render(&tokens[item_start(tokens, at)..=end]))
    })
}

fn find_fn(name: &str, code: TokenStream) -> Option<String> {
    find_map(code, &mut |tokens, at| {
        parse_fn(tokens, at, name).map(|(start, end)| render(&tokens[start..=end]))
    })
}

/// Calls `visit` with every position in `stream` and in the groups nested in it, in source
/// order, until it returns something.
fn find_map<T, F>(stream: TokenStream, visit: &mut F) -> Option<T>
where
    F: FnMut(&[TokenTree], usize) -> Option<T>,
{
    let tokens: Vec<TokenTree> = stream.into_iter().collect();

    for (at, token) in tokens.iter().enumerate() {
        if let Some(found) = visit(&tokens, at) {
            return Some(found);
        }
        if let TokenTree::Group(group) = token {
            if let Some(found) = find_map(group.stream(), visit) {
                return Some(found);
            }
        }
    }

    None
}

/// `impl [<generics>] [Trait for] Type [where ..] { body }`
struct ImplHeader<'a> {
    /// `None` for an inherent impl.
    trait_path: Option<&'a [TokenTree]>,
    self_ty: &'a [TokenTree],
    body: &'a Group,
    /// Index of `body`.
    end: usize,
}

fn parse_impl(tokens: &[TokenTree], at: usize) -> Option<ImplHeader<'_>> {
    // `-> impl Trait { .. }` and `x: impl Trait` are types, not impl blocks
    if !is_ident(&tokens[at], "impl") || !at_item_position(tokens, item_start(tokens, at)) {
        return None;
    }

    // skip the impl's own generics: `impl<T: Clone>` must not read as a `Clone` impl
    let mut header_start = at + 1;
    if tokens.get(header_start).is_some_and(|t| is_punct(t, '<')) {
        header_start = top_level(tokens, header_start).next()?.0;
    }

    let mut for_at = None;
    let mut where_at = None;
    for (i, token) in top_level(tokens, header_start) {
        match token {
            TokenTree::Group(body) if body.delimiter() == Delimiter::Brace => {
                let ty_start = for_at.map_or(header_start, |f| f + 1);
                return Some(ImplHeader {
                    trait_path: for_at.map(|f| &tokens[header_start..f]),
                    self_ty: &tokens[ty_start..where_at.unwrap_or(i)],
                    body,
                    end: i,
                });
            }
            TokenTree::Punct(p) if p.as_char() == ';' => return None,
            // `for<'a>` is a higher-ranked bound, not the `for` of `Trait for Type`
            TokenTree::Ident(ident)
                if ident == "for"
                    && for_at.is_none()
                    && where_at.is_none()
                    && !tokens.get(i + 1).is_some_and(|t| is_punct(t, '<')) =>
            {
                for_at = Some(i);
            }
            TokenTree::Ident(ident) if ident == "where" && where_at.is_none() => {
                where_at = Some(i);
            }
            _ => (),
        }
    }

    None
}

/// `fn name ..` up to its body, or to the `;` of a declaration without one, as the indices
/// of its first token (attributes and qualifiers included) and its last.
fn parse_fn(tokens: &[TokenTree], at: usize, name: &str) -> Option<(usize, usize)> {
    if !is_ident(&tokens[at], "fn") || !tokens.get(at + 1).is_some_and(|t| is_ident(t, name)) {
        return None;
    }

    top_level(tokens, at + 2)
        .find_map(|(i, token)| match token {
            TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => Some(i),
            TokenTree::Punct(p) if p.as_char() == ';' => Some(i),
            _ => None,
        })
        .map(|end| (item_start(tokens, at), end))
}

/// Index of the first token of the item whose keyword is at `keyword`, taking in its
/// outer attributes, visibility and qualifiers, e.g. `#[inline] pub(crate) unsafe fn`.
fn item_start(tokens: &[TokenTree], keyword: usize) -> usize {
    const QUALIFIERS: &[&str] = &[
        "pub", "default", "const", "async", "unsafe", "safe", "extern",
    ];

    let mut start = keyword;
    while start > 0 {
        let before = start.checked_sub(2).map(|i| &tokens[i]);
        start -= match &tokens[start - 1] {
            TokenTree::Ident(ident) if QUALIFIERS.iter().any(|q| ident == q) => 1,
            // `extern "C"`
            TokenTree::Literal(_) if before.is_some_and(|t| is_ident(t, "extern")) => 2,
            // `pub(crate)`
            TokenTree::Group(g)
                if g.delimiter() == Delimiter::Parenthesis
                    && before.is_some_and(|t| is_ident(t, "pub")) =>
            {
                2
            }
            // `#[attr]`
            TokenTree::Group(g)
                if g.delimiter() == Delimiter::Bracket
                    && before.is_some_and(|t| is_punct(t, '#')) =>
            {
                2
            }
            _ => break,
        };
    }

    start
}

/// Whether an item starting at `start` would be in item position: first in its block,
/// or after a `;`, a `{ .. }` or an inner attribute.
fn at_item_position(tokens: &[TokenTree], start: usize) -> bool {
    match start.checked_sub(1).map(|i| &tokens[i]) {
        None => true,
        Some(TokenTree::Punct(p)) => p.as_char() == ';',
        Some(TokenTree::Group(g)) => matches!(g.delimiter(), Delimiter::Brace | Delimiter::Bracket),
        _ => false,
    }
}

/// The tokens from `from` on that are not inside `<..>`, with their indices. Item headers
/// are flat token lists where only angle brackets nest, e.g. `impl<T: Fn() -> u8> Foo<{ N }>`.
fn top_level(tokens: &[TokenTree], from: usize) -> impl Iterator<Item = (usize, &TokenTree)> {
    let mut depth = 0_usize;

    tokens
        .iter()
        .enumerate()
        .skip(from)
        .filter(move |&(i, token)| {
            if let TokenTree::Punct(p) = token {
                match p.as_char() {
                    '<' => {
                        depth += 1;
                        return false;
                    }
                    // the `>` of `->` closes nothing
                    '>' if !(i > 0 && is_joint_punct(&tokens[i - 1], '-')) => {
                        depth = depth.saturating_sub(1);
                        return false;
                    }
                    _ => (),
                }
            }
            depth == 0
        })
}

/// Whether the path that `tokens` start with, e.g. `&'a mut ::core::fmt::Debug<T>`, ends
/// with the path `query`, e.g. `fmt::Debug`.
fn path_matches(tokens: &[TokenTree], query: &str) -> bool {
    let query: Vec<&str> = query
        .split('<')
        .next()
        .unwrap_or_default()
        .split("::")
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    let path = path_segments(tokens);

    !query.is_empty()
        && path.len() >= query.len()
        && path
            .iter()
            .rev()
            .zip(query.iter().rev())
            .all(|(a, b)| a == b)
}

fn path_segments(tokens: &[TokenTree]) -> Vec<String> {
    let mut iter = tokens.iter().peekable();

    // skip `&'a mut`, `dyn`, `*const`, `!` (negative impls) and `const` (const trait impls)
    while let Some(token) = iter.peek() {
        match token {
            TokenTree::Punct(p) if p.as_char() == '\'' => {
                // the lifetime's name
                iter.next();
            }
            TokenTree::Punct(p) if matches!(p.as_char(), '&' | '*' | '!') => (),
            TokenTree::Ident(ident) if ident == "mut" || ident == "dyn" || ident == "const" => (),
            _ => break,
        }
        iter.next();
    }

    let mut segments = Vec::new();
    for token in iter {
        match token {
            TokenTree::Ident(ident) => {
                segments.push(ident.to_string().trim_start_matches("r#").to_string());
            }
            TokenTree::Punct(p) if p.as_char() == ':' => (),
            // generic arguments, or the end of the path
            _ => break,
        }
    }

    segments
}

fn render(tokens: &[TokenTree]) -> String {
    tokens.iter().cloned().collect::<TokenStream>().to_string()
}

fn is_ident(token: &TokenTree, name: &str) -> bool {
    matches!(token, TokenTree::Ident(ident) if ident == name)
}

fn is_punct(token: &TokenTree, c: char) -> bool {
    matches!(token, TokenTree::Punct(p) if p.as_char() == c)
}

fn is_joint_punct(token: &TokenTree, c: char) -> bool {
    matches!(token, TokenTree::Punct(p) if p.as_char() == c && p.spacing() == Spacing::Joint)
}

#[cfg(test)]
mod tests {
    use super::*;

    // trimmed `-Zunpretty=expanded` output of a crate with derives, plus a few odd items
    const EXPANDED: &str = r#"
        #![feature(prelude_import)]
        extern crate std;
        #[prelude_import]
        use std::prelude::rust_2021::*;

        pub struct Foo { a: u8, }
        #[automatically_derived]
        impl ::core::fmt::Debug for Foo {
            #[inline]
            fn fmt(&self, f: &mut ::core::fmt::Formatter) -> ::core::fmt::Result {
                ::core::fmt::Formatter::debug_struct_field1_finish(f, "Foo", "a", &&self.a)
            }
        }
        #[automatically_derived]
        impl ::core::clone::Clone for Foo {
            #[inline]
            fn clone(&self) -> Foo { Foo { a: ::core::clone::Clone::clone(&self.a) } }
        }

        pub struct Bar<T: Clone>(T);
        #[automatically_derived]
        impl<T: ::core::fmt::Debug + Clone> ::core::fmt::Debug for Bar<T> {
            #[inline]
            fn fmt(&self, f: &mut ::core::fmt::Formatter) -> ::core::fmt::Result {
                ::core::fmt::Formatter::debug_tuple_field1_finish(f, "Bar", &&self.0)
            }
        }
        #[automatically_derived]
        impl<T: ::core::clone::Clone + Clone> ::core::clone::Clone for Bar<T> {
            #[inline]
            fn clone(&self) -> Bar<T> { Bar(::core::clone::Clone::clone(&self.0)) }
        }

        pub struct Unit;
        #[automatically_derived]
        impl ::core::clone::Clone for Unit {
            #[inline]
            fn clone(&self) -> Unit { *self }
        }

        pub fn make() -> impl fmt::Debug { Foo::new() }

        impl Foo {
            pub fn new() -> Self { Self { a: 1 } }
            pub async fn fetch(&self) -> u8 { self.a }
        }
        impl Bar<u8> {
            pub const fn new(x: u8) -> Self { Self(x) }
        }
        impl<T: Clone + fmt::Debug> fmt::Display for Bar<T> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Debug::fmt(&self.0, f)
            }
        }
        pub trait Greet {
            fn hi(&self);
            fn bye(&self) {}
        }
        impl Greet for Foo {
            fn hi(&self) {}
        }
        impl<F> Greet for F where F: Fn() -> u8 {
            fn hi(&self) { fn nested() {} }
        }
        const _: () = {
            impl<'a> Greet for &'a Unit {
                pub(crate) unsafe extern "C" fn hi(&self) {}
            }
        };
    "#;

    fn expanded() -> TokenStream {
        EXPANDED.parse().unwrap()
    }

    /// Tokenize and print `code` the way `render` does, to compare by tokens.
    fn tokens(code: &str) -> String {
        code.parse::<TokenStream>().unwrap().to_string()
    }

    fn filter<'a>(trait_name: Option<&'a str>, impl_for: Option<&'a str>) -> ImplFilter<'a> {
        ImplFilter {
            trait_name,
            impl_for,
        }
    }

    fn impl_header(trait_name: &str, impl_for: Option<&str>) -> String {
        let found = loc_impl(expanded(), filter(Some(trait_name), impl_for)).unwrap();
        let header_end = found.find('{').unwrap();
        found[..header_end].trim().to_string()
    }

    #[test]
    fn trait_impl() {
        assert_eq!(
            impl_header("Clone", None),
            tokens("#[automatically_derived] impl ::core::clone::Clone for Foo")
        );
        assert_eq!(
            impl_header("Debug", Some("Bar")),
            tokens("#[automatically_derived] impl<T: ::core::fmt::Debug + Clone> ::core::fmt::Debug for Bar<T>")
        );
        assert_eq!(
            impl_header("fmt::Display", Some("Bar")),
            tokens("impl<T: Clone + fmt::Debug> fmt::Display for Bar<T>")
        );
    }

    #[test]
    fn trait_in_generic_bounds_is_not_the_impl() {
        // `impl<T: Debug + Clone> Debug for Bar<T>` mentions Clone first
        assert_eq!(
            impl_header("Clone", Some("Bar")),
            tokens("#[automatically_derived] impl<T: ::core::clone::Clone + Clone> ::core::clone::Clone for Bar<T>")
        );
    }

    #[test]
    fn impl_trait_type_is_not_an_impl() {
        // `fn make() -> impl fmt::Debug { .. }` would read as an inherent `impl fmt::Debug`
        assert_eq!(loc_impl(expanded(), filter(None, Some("Debug"))), None);
    }

    #[test]
    fn impl_for_references_and_where_clauses() {
        assert_eq!(
            impl_header("Greet", Some("Unit")),
            tokens("impl<'a> Greet for &'a Unit")
        );
        assert_eq!(
            impl_header("Greet", Some("F")),
            tokens("impl<F> Greet for F where F: Fn() -> u8")
        );
    }

    #[test]
    fn function_anywhere() {
        assert_eq!(
            loc_function("new", expanded(), ImplFilter::default()),
            Some(tokens("pub fn new() -> Self { Self { a: 1 } }"))
        );
        assert_eq!(
            loc_function("fetch", expanded(), ImplFilter::default()),
            Some(tokens("pub async fn fetch(&self) -> u8 { self.a }"))
        );
        // a declaration ends at its `;`
        assert_eq!(
            loc_function("hi", expanded(), ImplFilter::default()),
            Some(tokens("fn hi(&self);"))
        );
    }

    #[test]
    fn function_in_trait_impl() {
        assert_eq!(
            loc_function("fmt", expanded(), filter(Some("Debug"), Some("Bar"))),
            Some(tokens(
                r#"#[inline]
                fn fmt(&self, f: &mut ::core::fmt::Formatter) -> ::core::fmt::Result {
                    ::core::fmt::Formatter::debug_tuple_field1_finish(f, "Bar", &&self.0)
                }"#
            ))
        );
        assert_eq!(
            loc_function("fmt", expanded(), filter(Some("Display"), None)),
            Some(tokens(
                r#"fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    fmt::Debug::fmt(&self.0, f)
                }"#
            ))
        );
        assert_eq!(
            loc_function("hi", expanded(), filter(Some("Greet"), Some("Foo"))),
            Some(tokens("fn hi(&self) {}"))
        );
        assert_eq!(
            loc_function("hi", expanded(), filter(Some("Greet"), Some("Unit"))),
            Some(tokens(r#"pub(crate) unsafe extern "C" fn hi(&self) {}"#))
        );
    }

    #[test]
    fn function_in_inherent_impl() {
        assert_eq!(
            loc_function("new", expanded(), filter(None, Some("Bar"))),
            Some(tokens("pub const fn new(x: u8) -> Self { Self(x) }"))
        );
    }

    #[test]
    fn function_nested_in_a_method() {
        assert_eq!(
            loc_function("nested", expanded(), filter(Some("Greet"), Some("F"))),
            Some(tokens("fn nested() {}"))
        );
    }

    #[test]
    fn function_not_in_matching_impl() {
        assert_eq!(
            loc_function("fmt", expanded(), filter(Some("Clone"), Some("Unit"))),
            None
        );
        assert_eq!(
            loc_function("new", expanded(), filter(Some("Clone"), None)),
            None
        );
    }

    #[test]
    fn structs() {
        assert_eq!(
            loc_struct("Foo", expanded()),
            Some(tokens("pub struct Foo { a: u8, }"))
        );
        assert_eq!(
            loc_struct("Bar", expanded()),
            Some(tokens("pub struct Bar<T: Clone>(T);"))
        );
        assert_eq!(
            loc_struct("Unit", expanded()),
            Some(tokens("pub struct Unit;"))
        );
    }
}
