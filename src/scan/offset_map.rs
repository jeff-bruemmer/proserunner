//! Where each byte of text built from a source is in the source.

/// The source offset of each byte of a view, such as a block's text, kept as runs of bytes that are
/// next to each other in both. A line of prose is one run, however long.
#[derive(Debug, Clone, Default)]
pub(super) struct OffsetMap {
    /// In view order. Each run ends where the next one starts.
    runs: Vec<Run>,
    /// How many view bytes are mapped.
    len: u32,
}

/// View byte `view + i` is source byte `source + i`.
#[derive(Debug, Clone, Copy)]
struct Run {
    view: u32,
    source: u32,
}

impl OffsetMap {
    /// Maps the next `len` view bytes to the source bytes from `source`.
    pub(super) fn extend(&mut self, source: usize, len: usize) {
        let source = source as u32;
        let continues = self
            .runs
            .last()
            .is_some_and(|r| r.source + (self.len - r.view) == source);
        if !continues && len > 0 {
            self.runs.push(Run {
                view: self.len,
                source,
            });
        }
        self.len += len as u32;
    }

    /// Maps each of the next `len` view bytes to source byte `source`.
    pub(super) fn repeat(&mut self, source: usize, len: usize) {
        for _ in 0..len {
            self.extend(source, 1);
        }
    }

    /// Maps the last view byte to `source` instead.
    pub(super) fn set_last(&mut self, source: usize) {
        let Some(last) = self.len.checked_sub(1) else {
            return;
        };
        self.len = last;
        self.runs.pop_if(|r| r.view == last);
        self.extend(source, 1);
    }

    /// The source offset of view byte `i`, or `None` past the end.
    pub(super) fn get(&self, i: usize) -> Option<usize> {
        let i = u32::try_from(i).ok().filter(|&i| i < self.len)?;
        let after = self.runs.partition_point(|r| r.view <= i);
        let run = self.runs.get(after.checked_sub(1)?)?;
        Some((run.source + (i - run.view)) as usize)
    }

    /// This map, with each source offset looked up in `outer`: what maps a
    /// view to a text, and `outer` the text to the source. Offsets past the
    /// end of `outer` map to its last.
    pub(super) fn through(&self, outer: &OffsetMap) -> OffsetMap {
        let mut out = OffsetMap::default();
        let last = (outer.len as usize).saturating_sub(1);
        for (i, run) in self.runs.iter().enumerate() {
            let end = self.runs.get(i + 1).map_or(self.len, |next| next.view);
            let (mut at, stop) = (run.source, run.source + (end - run.view));
            while at < stop {
                // As far as this run and the run of `outer` it's in go.
                let after = outer.runs.partition_point(|r| r.view <= at);
                let next = outer.runs.get(after).map_or(outer.len, |r| r.view);
                let to = if next > at { next.min(stop) } else { stop };
                match outer.get(at as usize) {
                    Some(source) => out.extend(source, (to - at) as usize),
                    None => {
                        let source = outer.get(last).unwrap_or(0);
                        out.repeat(source, (to - at) as usize);
                    }
                }
                at = to;
            }
        }
        out
    }

    /// Moves every source offset `by` bytes on.
    pub(super) fn shift(&mut self, by: usize) {
        for run in &mut self.runs {
            run.source += by as u32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offsets(map: &OffsetMap) -> Vec<usize> {
        (0..).map_while(|i| map.get(i)).collect()
    }

    #[test]
    fn bytes_in_a_row_share_a_run() {
        let mut map = OffsetMap::default();
        map.extend(4, 3);
        map.extend(7, 2);
        map.extend(20, 1);
        map.extend(20, 1);
        assert_eq!(offsets(&map), [4, 5, 6, 7, 8, 20, 20]);
        assert_eq!(map.runs.len(), 3);
        map.shift(10);
        assert_eq!(offsets(&map), [14, 15, 16, 17, 18, 30, 30]);
    }

    #[test]
    fn the_last_byte_can_move() {
        let mut map = OffsetMap::default();
        map.set_last(9);
        assert!(offsets(&map).is_empty());
        map.extend(4, 1);
        map.set_last(9);
        assert_eq!(offsets(&map), [9]);
        map.extend(10, 2);
        map.set_last(30);
        assert_eq!(offsets(&map), [9, 10, 30]);
    }

    #[test]
    fn a_map_through_another() {
        // Text bytes 0-2 are source 10-12, and 3-6 are source 20-23.
        let mut outer = OffsetMap::default();
        outer.extend(10, 3);
        outer.extend(20, 4);
        let mut inner = OffsetMap::default();
        inner.extend(1, 4);
        inner.extend(6, 1);
        assert_eq!(offsets(&inner.through(&outer)), [11, 12, 20, 21, 23]);
        // Past the end, the last byte stands in.
        let mut past = OffsetMap::default();
        past.extend(6, 3);
        assert_eq!(offsets(&past.through(&outer)), [23, 23, 23]);
        assert_eq!(offsets(&inner.through(&OffsetMap::default())), [0; 5]);
    }
}
