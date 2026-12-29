//! Pieces: the runs of source text a scanner gathers for a block.

/// A run of source text, and the source offset it starts at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Piece<'src> {
    pub at: usize,
    pub text: &'src str,
}

impl<'src> Piece<'src> {
    /// The source offset it ends at.
    pub(super) fn end(self) -> usize {
        self.at + self.text.len()
    }

    /// Its first `n` bytes.
    pub(super) fn until(self, n: usize) -> Self {
        Piece {
            at: self.at,
            text: &self.text[..n],
        }
    }

    /// What's after its first `n` bytes.
    pub(super) fn skip(self, n: usize) -> Self {
        Piece {
            at: self.at + n,
            text: &self.text[n..],
        }
    }

    /// What's left of it from source offset `at`, if that's in it.
    pub(super) fn from(self, at: usize) -> Self {
        self.skip(at.saturating_sub(self.at).min(self.text.len()))
    }
}
