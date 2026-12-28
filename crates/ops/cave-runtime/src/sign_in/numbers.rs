// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How the sign-ins go, for `/metrics` (`docs/adr/ADR-RUNTIME-METRICS-001.md`).
//! No name of a person and no address is in it.

use super::{Refused, SignIn};
use cave_auth::people::Gate;
use prometheus_client::collector::Collector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::ConstGauge;
use prometheus_client::registry::Registry;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelSet)]
struct Labels {
    result: &'static str,
}

const RESULTS: [&str; 4] = ["right", "wrong", "too_many", "failed"];

/// What has come of the names and passwords that were sent, since the start.
#[derive(Clone, Default)]
pub struct Counts(Family<Labels, Counter>);

impl Counts {
    pub fn count(&self, refused: Option<&Refused>) {
        let [right, wrong, too_many, failed] = RESULTS;
        let result = match refused {
            None | Some(Refused::ChangeIt) => right,
            Some(Refused::Wrong) => wrong,
            Some(Refused::TooMany) => too_many,
            Some(Refused::Nobody | Refused::Failed) => failed,
        };
        self.0.get_or_create(&Labels { result }).inc();
    }
}

impl SignIn {
    /// Adds the numbers of the people and of what they send to sign in.
    pub fn register(&self, registry: &mut Registry) {
        // None yet is a number, too.
        for result in RESULTS {
            drop(self.counts.0.get_or_create(&Labels { result }));
        }
        registry.register(
            "cave_password_checks",
            "Names and passwords that were sent, by what has come of them; nobody has looked at \
             those with too_many and failed",
            self.counts.0.clone(),
        );
        registry.register_collector(Box::new(People(self.gate.clone())));
    }
}

struct People(Gate);

impl fmt::Debug for People {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("People")
    }
}

impl Collector for People {
    fn encode(&self, mut encoder: DescriptorEncoder) -> fmt::Result {
        let numbers = self.0.people().and_then(|people| people.numbers().ok());
        let mut gauge = |name: &str, help: &str, values: &[(&[(&str, &str)], usize)]| {
            let kind = ConstGauge::new(0_i64).metric_type();
            let mut family = encoder.encode_descriptor(name, help, None, kind)?;
            for (labels, value) in values {
                let value = ConstGauge::new(i64::try_from(*value).unwrap_or(i64::MAX));
                match labels.is_empty() {
                    true => return value.encode(family),
                    false => value.encode(family.encode_family(labels)?)?,
                }
            }
            Ok::<_, fmt::Error>(())
        };
        gauge(
            "cave_people_readable",
            "Whether the server has its people and can read them: with 0 nobody signs in.",
            &[(&[], numbers.is_some().into())],
        )?;
        // Without them nobody knows how many there are.
        let Some(numbers) = numbers else {
            return Ok(());
        };
        let people = [(&[][..], numbers.people)];
        gauge(
            "cave_people",
            "People who are kept, disabled ones too.",
            &people,
        )?;
        gauge(
            "cave_sessions",
            "Sessions that go on, at the portal and at the image registry.",
            &[
                (&[("kind", "portal")], numbers.portal),
                (&[("kind", "registry")], numbers.registry),
            ],
        )
    }
}
