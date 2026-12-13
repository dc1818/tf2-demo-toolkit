use super::{arrow_saves, check_runtime, uber_saves, Candidate, DemoContext, EventRecord, Round};
use crate::scheduler::RuntimeGovernor;
use anyhow::Result;
use serde_json::Value;
use std::sync::atomic::AtomicBool;

#[derive(Default)]
pub(super) struct Findings {
    arrows: Vec<arrow_saves::Pending>,
    ubers: Vec<uber_saves::Proof>,
}

impl Findings {
    pub(super) fn append_candidates(
        self,
        context: &DemoContext,
        source_demo: &str,
        map_name: &str,
        candidates: &mut Vec<Candidate>,
    ) {
        arrow_saves::append_candidates(self.arrows, context, source_demo, map_name, candidates);
        uber_saves::append_candidates(self.ubers, context, source_demo, map_name, candidates);
    }
}

pub(super) struct Scanner<'a> {
    events: &'a [EventRecord],
    next_event: usize,
    arrow: Option<arrow_saves::Detector<'a>>,
    uber: Option<uber_saves::Detector<'a>>,
    cancelled: Option<&'a AtomicBool>,
    governor: Option<&'a RuntimeGovernor>,
}

impl<'a> Scanner<'a> {
    pub(super) fn new(
        events: &'a [EventRecord],
        rounds: &'a [Round],
        context: &'a DemoContext,
        manifest: &Value,
        map_name: &str,
        cancelled: Option<&'a AtomicBool>,
        governor: Option<&'a RuntimeGovernor>,
    ) -> Option<Self> {
        let interval = manifest.get("server_tick_interval").and_then(Value::as_f64)
            .filter(|value| value.is_finite() && (0.001..=0.1).contains(value))?;
        let tick_rate = 1.0 / interval;
        let arrow = arrow_saves::Detector::configured(events, rounds, context, tick_rate);
        let uber = uber_saves::Detector::configured(events, rounds, context, manifest, map_name, tick_rate);
        if (arrow.is_none() && uber.is_none())
            || events.first().is_some_and(|event| event.packet_sequence < -1)
            || events.windows(2).any(|pair| pair[0].packet_sequence > pair[1].packet_sequence)
        {
            return None;
        }
        Some(Self { events, next_event: 0, arrow, uber, cancelled, governor })
    }

    // The state sample describes the completed packet. Process its events
    // first so that detection can inspect the state before and after the packet.
    pub(super) fn state(&mut self, record: &Value) -> Result<()> {
        let sequence = record.get("packet_sequence").and_then(Value::as_i64);
        let last_packet = self.advance_events(sequence.unwrap_or(-1))?;
        let in_event_stream = self.next_event < self.events.len()
            || last_packet.is_some_and(|packet| Some(packet) == sequence);
        // After the last event, each detector only needs state for open cases.
        if let Some(arrow) = self.arrow.as_mut() {
            if in_event_stream || arrow.has_pending() {
                arrow.state(record);
            }
        }
        if let Some(uber) = self.uber.as_mut() {
            if in_event_stream || uber.has_pending() {
                uber.state(record);
            }
        }
        Ok(())
    }

    fn advance_events(&mut self, through: i64) -> Result<Option<i64>> {
        let mut last_packet = None;
        while let Some(event) = self.events.get(self.next_event) {
            let packet = event.packet_sequence;
            if packet > through {
                break;
            }
            let end = self.next_event + self.events[self.next_event..].iter()
                .take_while(|event| event.packet_sequence == packet).count();
            if self.next_event / 1024 != end / 1024 {
                check_runtime(self.cancelled, self.governor)?;
            }
            let group = &self.events[self.next_event..end];
            if let Some(arrow) = self.arrow.as_mut() {
                arrow.packet(group);
            }
            if let Some(uber) = self.uber.as_mut() {
                uber.packet(group);
            }
            self.next_event = end;
            last_packet = Some(packet);
        }
        Ok(last_packet)
    }

    pub(super) fn finish(mut self) -> Result<Findings> {
        check_runtime(self.cancelled, self.governor)?;
        self.advance_events(i64::MAX)?;
        Ok(Findings {
            arrows: self.arrow.map_or_else(Vec::new, arrow_saves::Detector::into_saves),
            ubers: self.uber.map_or_else(Vec::new, uber_saves::Detector::finish),
        })
    }
}
