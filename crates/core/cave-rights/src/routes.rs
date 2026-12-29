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

/// What is given for the route `path` with `method`: what [`decided`] says, and
/// `otherwise` if and only if the route is in neither list. The front door gives
/// the administrator of the platform for that.
pub fn who_may_use<A: Copy>(
    method: &str,
    path: &str,
    ones: &[One<A>],
    groups: &[Group<A>],
    otherwise: A,
) -> A {
    decided(method, path, ones, groups).unwrap_or(otherwise)
}

/// What the lists give for the route `path` with `method`; `None` if and only if
/// it is in neither.
///
/// The first line in `ones` that has the method and the path decides. If there
/// is none, of all groups that the path is in the one with the longest path
/// does. `HEAD` is the same as `GET`.
pub fn decided<A: Copy>(
    method: &str,
    path: &str,
    ones: &[One<A>],
    groups: &[Group<A>],
) -> Option<A> {
    // HEAD is answered by the handler of GET.
    let reads = matches!(method, "GET" | "HEAD");
    let method = if reads { "GET" } else { method };
    for (of, pattern, access) in ones {
        if *of == method && fits(pattern, path) {
            return Some(*access);
        }
    }
    let mut longest: Option<&Group<A>> = None;
    for group in groups {
        // Of two that are the same the last one counts.
        if is_below(path, group.0) && longest.is_none_or(|one| one.0.len() <= group.0.len()) {
            longest = Some(group);
        }
    }
    let (_, read, write) = longest?;
    Some(if reads { *read } else { *write })
}

/// Whether both have the same number of parts, and each part of `pattern` is `*`
/// or the one of `path`.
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

/// True if and only if `path` is `group`, or `group` with a `/` and more behind
/// it.
pub fn is_below(path: &str, group: &str) -> bool {
    match path.strip_prefix(group) {
        Some(rest) => rest.is_empty() || rest.starts_with('/'),
        None => false,
    }
}
