//! Automatic rules: what is watched, over which limit, for how long, and what is then done.

/// What is measured. The unit of the limit: 0.01% of the PC, MB, KB/s, KB/s.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Of {
    Cpu = 1,
    Memory = 2,
    Disk = 3,
    Network = 4,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Then {
    Tell = 1,
    Lower = 2,
    Efficiency = 3,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Auto {
    pub of: Of,
    pub limit: u32,
    pub minutes: u16,
    pub then: Then,
}

/// The bits of `minutes`.
const MINUTES: u64 = 0xFFF;

impl Auto {
    /// `Rule::value`: bits 0..4 what, 4..8 action, 8..20 minutes (at most 4095), 20..52 limit.
    pub fn pack(self) -> i64 {
        let minutes = u64::from(self.minutes).min(MINUTES);
        let v =
            self.of as u64 | (self.then as u64) << 4 | minutes << 8 | u64::from(self.limit) << 20;
        v as i64
    }

    /// `None` for anything that `pack` does not make, and for a limit or a time of zero.
    pub fn unpack(v: i64) -> Option<Auto> {
        let v = u64::try_from(v).ok().filter(|v| v >> 52 == 0)?;
        let of = [Of::Cpu, Of::Memory, Of::Disk, Of::Network];
        let then = [Then::Tell, Then::Lower, Then::Efficiency];
        let auto = Auto {
            of: of.into_iter().find(|o| *o as u64 == v & 0xF)?,
            then: then.into_iter().find(|t| *t as u64 == v >> 4 & 0xF)?,
            minutes: (v >> 8 & MINUTES) as u16,
            limit: (v >> 20) as u32,
        };
        (auto.minutes > 0 && auto.limit > 0).then_some(auto)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_is_packed_and_unpacked_and_nonsense_is_not() {
        let a = Auto {
            of: Of::Network,
            limit: u32::MAX,
            minutes: 4095,
            then: Then::Efficiency,
        };
        assert_eq!(Auto::unpack(a.pack()), Some(a));
        let b = Auto {
            of: Of::Cpu,
            limit: 2500,
            minutes: 10,
            then: Then::Tell,
        };
        assert_eq!(Auto::unpack(b.pack()), Some(b));
        for v in [
            0,
            -1,
            i64::MIN,
            1 << 52 | b.pack(),
            5 | 1 << 4 | 1 << 8 | 1 << 20,
        ] {
            assert_eq!(Auto::unpack(v), None, "{v:x}");
        }
        // No action, no time, no limit.
        for v in [b.pack() & !0xF0, b.pack() & !0xF_FF00, b.pack() & 0xF_FFFF] {
            assert_eq!(Auto::unpack(v), None, "{v:x}");
        }
    }
}
