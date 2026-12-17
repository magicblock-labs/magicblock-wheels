/// Possible remainders of an encoded length modulo eight. Bit `r` means that
/// the length can be `r` modulo eight. Layout macros use these sets at compile time.
#[derive(Clone, Copy)]
pub struct LengthResidues(u8);

impl LengthResidues {
    pub const ANY: Self = Self(u8::MAX);

    pub const fn of(len: usize) -> Self {
        Self(1 << (len % 8))
    }

    pub const fn union(choices: &[Self]) -> Self {
        let mut mask = 0;
        let mut index = 0;
        while index < choices.len() {
            mask |= choices[index].0;
            index += 1;
        }
        Self(mask)
    }

    /// Add a fixed number of bytes, such as a tag or count header.
    pub const fn shifted(self, bytes: usize) -> Self {
        Self(self.0.rotate_left((bytes % 8) as u32))
    }

    /// Lengths of two fields encoded one after the other.
    pub const fn plus(self, next: Self) -> Self {
        let mut sums = 0;
        let mut bits = self.0;
        while bits != 0 {
            sums |= next.0.rotate_left(bits.trailing_zeros());
            bits &= bits - 1;
        }
        Self(sums)
    }

    /// An optional payload can also occupy zero bytes.
    pub const fn optional(self) -> Self {
        Self(self.0 | 1)
    }

    /// Lengths for zero or more entries. There are only eight possible
    /// remainders, so stop once another entry adds no new one.
    pub const fn repeated(self) -> Self {
        let mut lengths = Self::of(0);
        loop {
            let next = lengths.0 | lengths.plus(self).0;
            if next == lengths.0 {
                return lengths;
            }
            lengths = Self(next);
        }
    }

    /// Returns the common remainder if all lengths agree for this alignment.
    pub const fn single_modulo(self, modulus: usize) -> Option<usize> {
        assert!(matches!(modulus, 1 | 2 | 4 | 8));
        let mut bits = self.0;
        if bits == 0 {
            return None;
        }
        let first = bits.trailing_zeros() as usize % modulus;
        while bits != 0 {
            if bits.trailing_zeros() as usize % modulus != first {
                return None;
            }
            bits &= bits - 1;
        }
        Some(first)
    }
}
