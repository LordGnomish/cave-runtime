// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a SAML document takes in memory while it is read. In a file of its
//! own, because it counts everything this process allocates.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use cave_auth::saml::xml_signature::verify_document;

struct Counting;

static NOW: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the allocator of the system as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = NOW.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        MOST.fetch_max(now, Ordering::Relaxed);
        // SAFETY: the caller keeps the rules of `alloc`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, memory: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller keeps the rules of `dealloc`.
        unsafe { System.dealloc(memory, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The most memory `document` takes while it is read.
fn most(document: &str) -> usize {
    let before = NOW.load(Ordering::Relaxed);
    MOST.store(before, Ordering::Relaxed);
    assert!(verify_document(document.as_bytes(), &[]).is_err());
    MOST.load(Ordering::Relaxed) - before
}

#[test]
fn a_document_takes_memory_in_proportion_to_its_length() {
    let declare = |count: usize| -> String {
        (0..count)
            .map(|n| format!(r#" xmlns:n{n}="urn:{n}""#))
            .collect()
    };
    let children = r#"<b xmlns:m="urn:m"/>"#.repeat(5_000);
    let scopes = format!("<a{}>{children}</a>", declare(60));
    let name = format!(
        r#"<n:a xmlns:n="{}">{}</n:a>"#,
        "n".repeat(100_000),
        "<n:b/>".repeat(5_000)
    );
    for document in [scopes, name] {
        let most = most(&document);
        assert!(
            most < 40 * document.len(),
            "{most} octets for {}",
            document.len()
        );
    }
}
