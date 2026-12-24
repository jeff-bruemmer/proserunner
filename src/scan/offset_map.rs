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
}
