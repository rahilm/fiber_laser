//! In-memory card link bypassing sockets and simulator threads.
//! Mirrors `rebuild/rslaser/controller/memlink.py`.

use crate::simulator::CardSimulator;
use rslaser_supervisor::{Clock, DatagramLink, LinkError};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

/// One channel's in-memory link calling `CardSimulator::handle()` directly.
pub struct MemoryLink {
    sim: Arc<CardSimulator>,
    clock: Arc<dyn Clock>,
    pending: VecDeque<Vec<u8>>,
}

impl MemoryLink {
    pub fn new(sim: Arc<CardSimulator>, clock: Arc<dyn Clock>) -> Self {
        Self {
            sim,
            clock,
            pending: VecDeque::new(),
        }
    }
}

impl DatagramLink for MemoryLink {
    fn send(&mut self, data: &[u8]) -> Result<(), LinkError> {
        if let Some(reply) = self.sim.handle(data) {
            self.pending.push_back(reply);
        }
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, LinkError> {
        if let Some(front) = self.pending.pop_front() {
            return Ok(Some(front));
        }
        self.clock.sleep(timeout.as_secs_f64());
        Ok(self.pending.pop_front())
    }

    fn drain(&mut self) {
        self.pending.clear();
    }

    fn close(&mut self) {
        self.pending.clear();
    }
}
