// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The names of fields in messages. A walk over an object keeps the steps to
//! where it is, and writes them out only for a message; and a message names
//! some of the fields and not all, however many are wrong.

use serde_json::Value;

/// How many fields a message names at most.
pub const MOST: usize = 100;

/// The length of one name at most, in bytes.
const LONGEST: usize = 1000;

/// Adds a name to the ones for a message, unless there are enough. `name` is
/// only written then.
pub fn add(names: &mut Vec<String>, name: impl FnOnce() -> String) {
    if names.len() < MOST {
        names.push(shortened(name()));
    }
}

/// A text that is not longer than a name may be.
pub fn shortened(mut text: String) -> String {
    if text.len() > LONGEST {
        let end = (0..=LONGEST).rev().find(|at| text.is_char_boundary(*at));
        text.truncate(end.unwrap_or_default());
        text.push_str("...");
    }
    text
}

/// One step to a value.
#[derive(Debug, Clone)]
pub enum Step {
    Field(String),
    Index(usize),
}

/// The steps as one name: `spec.containers[0].image`.
pub fn joined(steps: &[Step]) -> String {
    let mut out = String::new();
    for step in steps {
        match step {
            Step::Field(name) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(name);
            }
            Step::Index(index) => out.push_str(&format!("[{index}]")),
        }
    }
    out
}

/// The length of the JSON of a value.
pub fn size(value: &Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Counting never fails.
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_message_has_some_names_of_some_length() {
        let mut names = Vec::new();
        for i in 0..2 * MOST {
            add(&mut names, || format!("{i}{}", "ä".repeat(LONGEST)));
        }
        assert_eq!(names.len(), MOST);
        assert!(names.iter().all(|name| name.len() <= LONGEST + 3));
        assert!(names[0].starts_with("0ä") && names[0].ends_with("ä..."));
    }

    #[test]
    fn steps_are_joined_as_in_kubernetes() {
        let steps = [
            Step::Field("spec".into()),
            Step::Field("containers".into()),
            Step::Index(3),
            Step::Field("image".into()),
        ];
        assert_eq!(joined(&steps), "spec.containers[3].image");
        assert_eq!(joined(&[]), "");
    }

    #[test]
    fn the_size_is_that_of_the_json() {
        let value = json!({ "a": ["ä", 1.5, null], "b": {} });
        assert_eq!(size(&value), value.to_string().len());
    }
}
