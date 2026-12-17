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
