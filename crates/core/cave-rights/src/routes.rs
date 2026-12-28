// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Which line of a table of routes is about a request.
//!
//! What a table gives, `A`, is up to whoever has it. A path is as the router has
//! it, with the names of its parameters.

/// One route: the method, the path and what is given. `*` is any one part of a
/// path.
pub type One<A> = (&'static str, &'static str, A);

/// A path and everything below it: what is given to whoever reads there, and to
/// whoever does anything else.
pub type Group<A> = (&'static str, A, A);

/// What is given for the route `path` with `method`: what the lists say, and
/// `otherwise` if it is in neither.
pub fn who_may_use<A: Copy>(
    method: &str,
    path: &str,
    ones: &[One<A>],
    groups: &[Group<A>],
    otherwise: A,
) -> A {
    decided(method, path, ones, groups).unwrap_or(otherwise)
}

/// The same; `None` if it is in neither list.
pub fn decided<A: Copy>(
    method: &str,
    path: &str,
    ones: &[One<A>],
    groups: &[Group<A>],
) -> Option<A> {
    // HEAD is answered by the handler of GET.
    let reads = matches!(method, "GET" | "HEAD");
    let method = if reads { "GET" } else { method };
    let one = ones
        .iter()
        .find(|(of, pattern, _)| *of == method && fits(pattern, path));
    if let Some((_, _, access)) = one {
        return Some(*access);
    }
    let around = groups.iter().filter(|(group, ..)| is_below(path, group));
    let (_, read, write) = around.max_by_key(|(group, ..)| group.len())?;
    Some(if reads { *read } else { *write })
}

fn fits(pattern: &str, path: &str) -> bool {
    let (mut pattern, mut path) = (pattern.split('/'), path.split('/'));
    loop {
        match (pattern.next(), path.next()) {
            (None, None) => return true,
            (Some("*"), Some(_)) => {}
            (Some(one), Some(other)) if one == other => {}
            _ => return false,
        }
    }
}

/// Whether `path` is `group` or below it.
pub fn is_below(path: &str, group: &str) -> bool {
    let rest = path.strip_prefix(group);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}
