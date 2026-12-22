//! Run-length-encoded `PackedWire` representation of FIFO wire frames.

use serde::{Deserialize, Serialize};

/// Run-length encoded FIFO word stream preserving frame-for-frame identity with raw `Vec<Vec<u32>>`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PackedWire {
    pub items: Vec<(u32, Vec<u32>)>,
    pub total_items: usize,
}

/// Zero-allocation iterator over individual frames stored inside a [`PackedWire`].
pub struct PackedFrames<'a> {
    items: &'a [(u32, Vec<u32>)],
    run_idx: usize,
    rem: u32,
}

impl<'a> Iterator for PackedFrames<'a> {
    type Item = &'a [u32];

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        while self.run_idx < self.items.len() {
            if self.rem > 0 {
                self.rem -= 1;
                return Some(self.items[self.run_idx].1.as_slice());
            }
            self.run_idx += 1;
            if self.run_idx < self.items.len() {
                self.rem = self.items[self.run_idx].0;
            }
        }
        None
    }
}

impl PackedWire {
    pub fn encode(raw: &[Vec<u32>]) -> Self {
        let mut items: Vec<(u32, Vec<u32>)> = Vec::new();
        for frame in raw {
            if let Some(last) = items.last_mut()
                && last.1 == *frame
                && last.0 < u32::MAX
            {
                last.0 += 1;
            } else {
                items.push((1, frame.clone()));
            }
        }
        Self {
            items,
            total_items: raw.len(),
        }
    }

    pub fn decode(&self) -> Vec<Vec<u32>> {
        let mut out = Vec::with_capacity(self.total_items);
        for (cnt, frame) in &self.items {
            for _ in 0..*cnt {
                out.push(frame.clone());
            }
        }
        out
    }

    pub fn iter_frames(&self) -> PackedFrames<'_> {
        let rem = self.items.first().map_or(0, |(c, _)| *c);
        PackedFrames {
            items: &self.items,
            run_idx: 0,
            rem,
        }
    }

    pub fn len(&self) -> usize {
        self.total_items
    }

    pub fn is_empty(&self) -> bool {
        self.total_items == 0
    }

    pub fn frame_slice(&self, start: usize, end: usize) -> Vec<Vec<u32>> {
        if start >= end || start >= self.total_items {
            return Vec::new();
        }
        let end = end.min(self.total_items);
        let mut out = Vec::with_capacity(end - start);
        let mut pos = 0usize;
        for (cnt, frame) in &self.items {
            let run_end = pos + (*cnt as usize);
            if run_end <= start {
                pos = run_end;
                continue;
            }
            if pos >= end {
                break;
            }
            let lo = pos.max(start);
            let hi = run_end.min(end);
            for _ in lo..hi {
                out.push(frame.clone());
            }
            pos = run_end;
        }
        out
    }
}
