// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The parts that make this computer a node ([`crate::parts`]), and the network
//! of its pods. Without `--run-pods` there are none, and they have no series.

use super::process::write;
use crate::parts::{Board, State};
use prometheus_client::collector::Collector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeMetric};
use prometheus_client::metrics::MetricType;
use prometheus_client::metrics::counter::ConstCounter;
use prometheus_client::metrics::gauge::ConstGauge;
use prometheus_client::registry::Registry;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

/// What the parts of a node note.
#[derive(Debug, Clone, Default)]
pub struct Node {
    /// `None` as long as nobody has looked.
    warnings: Arc<Mutex<Option<usize>>>,
}

impl Node {
    /// So many warnings the network of the pods has, or nobody can say.
    pub fn network_has(&self, warnings: Option<usize>) {
        *self.warnings.lock().unwrap_or_else(PoisonError::into_inner) = warnings;
    }

    pub fn register(&self, registry: &mut Registry, board: Board) {
        let node = self.clone();
        registry.register_collector(Box::new(Now { node, board }));
    }
}

/// How the parts are when somebody asks.
#[derive(Debug)]
struct Now {
    node: Node,
    board: Board,
}

impl Collector for Now {
    fn encode(&self, mut encoder: DescriptorEncoder) -> fmt::Result {
        let parts = self.board.all();
        if !parts.is_empty() {
            let mut ready = encoder.encode_descriptor(
                "cave_part_ready",
                "Whether a part of this node is ready.",
                None,
                MetricType::Gauge,
            )?;
            for part in &parts {
                let is_ready = i64::from(part.state == State::Ready);
                let labels = [("part", part.name)];
                ConstGauge::new(is_ready).encode(ready.encode_family(&labels)?)?;
            }
            let mut starts = encoder.encode_descriptor(
                "cave_part_starts",
                "How often a part of this node has started; it does again when it has ended.",
                None,
                MetricType::Counter,
            )?;
            for part in &parts {
                let labels = [("part", part.name)];
                ConstCounter::new(part.starts).encode(starts.encode_family(&labels)?)?;
            }
        }
        let warnings = *self
            .node
            .warnings
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(warnings) = warnings else {
            return Ok(());
        };
        write(
            &mut encoder,
            "cave_pod_network_warnings",
            "What is wrong with the network of the pods of this node; the log says it.",
            &ConstGauge::new(warnings as i64),
        )
    }
}
