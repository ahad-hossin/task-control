//! Packed list byte format (plan section 2). T1.

use crate::model::{DevUse, Entry, NF};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PackError {
    /// Unknown format version byte.
    Version(u8),
    /// The bytes end early or are damaged in any other way.
    Truncated,
}

const VERSION: u8 = 1;
const FLAG_FULL: u8 = 1;
const KNOWN: u32 = (1 << NF) - 1;

/// Mask bits at `NF` and above have no value in `Entry` and are not written.
pub fn encode(entries: &[Entry], full: bool) -> Vec<u8> {
    let mut out = vec![VERSION, if full { FLAG_FULL } else { 0 }];
    put_varint(&mut out, entries.len() as u64);
    for e in entries {
        let mask = e.mask & KNOWN;
        put_varint(&mut out, u64::from(e.id));
        put_varint(&mut out, u64::from(mask));
        for (i, v) in e.v.iter().enumerate() {
            if mask >> i & 1 == 1 {
                put_varint(&mut out, *v);
            }
        }
    }
    out
}

/// Returns the full-list flag and the entries. Fields of bits this build does not know are read and dropped.
/// The bytes come from a file that may be damaged: any input returns `Ok` or `Err`, never a panic.
pub fn decode(bytes: &[u8]) -> Result<(bool, Vec<Entry>), PackError> {
    match bytes.first() {
        None => return Err(PackError::Truncated),
        Some(&VERSION) => {}
        Some(&v) => return Err(PackError::Version(v)),
    }
    let full = bytes.get(1).ok_or(PackError::Truncated)? & FLAG_FULL != 0;
    let mut pos = 2;
    let count = get_varint(bytes, &mut pos)?;
    // An entry is at least 2 bytes, so a larger count is damage. This also bounds the allocation by the input.
    let most = ((bytes.len() - pos) / 2) as u64;
    if count > most {
        return Err(PackError::Truncated);
    }
    let mut entries = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let id = u32::try_from(get_varint(bytes, &mut pos)?).map_err(|_| PackError::Truncated)?;
        let mask = get_varint(bytes, &mut pos)?;
        let mut e = Entry {
            id,
            mask: mask as u32 & KNOWN,
            ..Entry::default()
        };
        for i in 0..u64::BITS as usize {
            if mask >> i & 1 == 1 {
                let v = get_varint(bytes, &mut pos)?;
                if i < NF {
                    e.v[i] = v;
                }
            }
        }
        entries.push(e);
    }
    Ok((full, entries))
}

/// Apps with nothing are left out. Without any device the result is empty, which is "unknown".
pub fn encode_use(all: &[DevUse]) -> Vec<u8> {
    if all.is_empty() {
        return Vec::new();
    }
    let mut out = vec![VERSION];
    put_varint(&mut out, all.len() as u64);
    for d in all {
        let used = || d.apps.iter().filter(|a| a.1 | a.2 != 0);
        for v in [d.dev, d.secs, used().count() as u32] {
            put_varint(&mut out, v.into());
        }
        for &(app, a, b) in used() {
            for v in [app.into(), a, b] {
                put_varint(&mut out, v);
            }
        }
    }
    out
}

/// What `encode_use` was given. Damaged bytes are an error, as for `decode`.
pub fn decode_use(bytes: &[u8]) -> Result<Vec<DevUse>, PackError> {
    match bytes.first() {
        None => return Ok(Vec::new()),
        Some(&VERSION) => {}
        Some(&v) => return Err(PackError::Version(v)),
    }
    let mut pos = 1;
    let mut next = || get_varint(bytes, &mut pos);
    let id = |v: u64| u32::try_from(v).map_err(|_| PackError::Truncated);
    let mut out = Vec::new();
    // Nothing is allocated ahead, so a count that is damage ends where the bytes do.
    for _ in 0..next()? {
        let (dev, secs) = (id(next()?)?, id(next()?)?);
        let mut apps = Vec::new();
        for _ in 0..next()? {
            apps.push((id(next()?)?, next()?, next()?));
        }
        out.push(DevUse { dev, secs, apps });
    }
    Ok(out)
}

/// The part of `dev`. `None` when it is not known.
pub fn use_of(bytes: &[u8], dev: u32) -> Option<DevUse> {
    let all = decode_use(bytes).ok()?;
    all.into_iter().find(|d| d.dev == dev && d.secs > 0)
}

/// Appends `v` as unsigned LEB128.
pub fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Reads one unsigned LEB128 value at `*pos` and advances `*pos` past it.
/// A value longer than 10 bytes or wider than 64 bits is an error; `*pos` is left unchanged on error.
pub fn get_varint(bytes: &[u8], pos: &mut usize) -> Result<u64, PackError> {
    let rest = bytes.get(*pos..).ok_or(PackError::Truncated)?;
    let mut v = 0u64;
    for (i, &b) in rest.iter().take(10).enumerate() {
        // The 10th byte holds bit 63 only.
        if i == 9 && b > 1 {
            break;
        }
        v |= u64::from(b & 0x7F) << (7 * i);
        if b < 0x80 {
            *pos += i + 1;
            return Ok(v);
        }
    }
    Err(PackError::Truncated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, A_CPU, A_MEM, A_PROCS, NS, SYS_COLS, SYS_KIND};

    fn varint(v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint(&mut out, v);
        out
    }

    fn sample() -> Entry {
        let mut e = Entry {
            id: 5,
            mask: 1 << A_CPU | 1 << A_MEM | 1 << A_PROCS,
            ..Entry::default()
        };
        e.v[A_CPU] = 120;
        e.v[A_MEM] = 2048;
        e.v[A_PROCS] = 3;
        e
    }

    /// 200 entries from a plain LCG with a fixed seed.
    fn random_entries() -> Vec<Entry> {
        let mut s = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            s = s
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            s >> 11
        };
        (0..200)
            .map(|_| {
                let mut e = Entry {
                    id: next() as u32,
                    mask: next() as u32 & KNOWN,
                    ..Entry::default()
                };
                for i in 0..NF {
                    if e.mask >> i & 1 == 1 {
                        // Shifted so that every varint length appears.
                        e.v[i] = (next() << 11) >> (next() % 64);
                    }
                }
                e
            })
            .collect()
    }

    #[test]
    fn varints() {
        assert_eq!(varint(0), [0x00]);
        assert_eq!(varint(127), [0x7F]);
        assert_eq!(varint(128), [0x80, 0x01]);
        assert_eq!(varint(300), [0xAC, 0x02]);
        let max = varint(u64::MAX);
        assert_eq!(max.len(), 10);
        let mut pos = 0;
        assert_eq!(get_varint(&max, &mut pos), Ok(u64::MAX));
        assert_eq!(pos, 10);
    }

    #[test]
    fn bad_varints() {
        let cases: [&[u8]; 5] = [
            &[],
            &[0x80],
            &[0xFF; 9],
            // 11 bytes.
            &[
                0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01,
            ],
            // 10 bytes, but the value needs 65 bits.
            &[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x02],
        ];
        for bytes in cases {
            let mut pos = 0;
            assert_eq!(get_varint(bytes, &mut pos), Err(PackError::Truncated));
            assert_eq!(pos, 0);
        }
        let mut pos = usize::MAX;
        assert_eq!(get_varint(&[0], &mut pos), Err(PackError::Truncated));
    }

    /// A row from before the frame fields reads as before, without them. A build from before them
    /// leaves their bits out the same way.
    #[test]
    fn a_row_without_frames_reads_as_before() {
        use crate::model::A_FRAMES;
        let old = sample();
        let bytes = encode(&[old], true);
        let (_, read) = decode(&bytes).unwrap();
        assert_eq!(read, [old]);
        assert_eq!(read[0].mask >> A_FRAMES, 0);

        let mut new = old;
        new.v[A_FRAMES] = 90;
        new.mask |= 1 << A_FRAMES;
        assert_eq!(decode(&encode(&[new], true)).unwrap().1, [new]);
    }

    #[test]
    fn known_bytes() {
        assert_eq!(
            encode(&[sample()], true),
            [0x01, 0x01, 0x01, 0x05, 0x83, 0x02, 0x78, 0x80, 0x10, 0x03]
        );
    }

    #[test]
    fn round_trip() {
        let entries = random_entries();
        for full in [false, true] {
            assert_eq!(decode(&encode(&entries, full)), Ok((full, entries.clone())));
        }
        assert_eq!(decode(&encode(&[], false)), Ok((false, vec![])));
    }

    #[test]
    fn unknown_field_is_dropped() {
        let bytes = [
            0x01, 0x01, 0x01, 0x05, 0x83, 0x82, 0x40, 0x78, 0x80, 0x10, 0x03, 0x2A,
        ];
        assert_eq!(decode(&bytes), Ok((true, vec![sample()])));
    }

    #[test]
    fn unknown_version() {
        assert_eq!(decode(&[9]), Err(PackError::Version(9)));
        assert_eq!(decode(&[9, 1, 0]), Err(PackError::Version(9)));
    }

    #[test]
    fn every_prefix_is_truncated() {
        let blob = encode(&random_entries(), true);
        for len in 0..blob.len() {
            assert_eq!(decode(&blob[..len]), Err(PackError::Truncated), "{len}");
        }
    }

    #[test]
    fn exit_marker() {
        let e = Entry {
            id: 7,
            mask: 1 << A_PROCS,
            ..Entry::default()
        };
        let bytes = encode(&[e], false);
        assert_eq!(bytes, [0x01, 0x00, 0x01, 0x07, 0x80, 0x02, 0x00]);
        assert_eq!(decode(&bytes), Ok((false, vec![e])));
    }

    #[test]
    fn damaged_input() {
        // A huge entry count with nothing behind it: rejected before any allocation.
        let mut huge = vec![1, 0];
        put_varint(&mut huge, u64::MAX);
        assert_eq!(decode(&huge), Err(PackError::Truncated));
        // An id that does not fit in 32 bits.
        let mut wide = vec![1, 0, 1];
        put_varint(&mut wide, 1 << 32);
        wide.push(0);
        assert_eq!(decode(&wide), Err(PackError::Truncated));
        // A mask with all 64 bits and no values.
        let mut mask = vec![1, 0, 1, 5];
        put_varint(&mut mask, u64::MAX);
        assert_eq!(decode(&mask), Err(PackError::Truncated));
        // Every single-byte change and every cut of a small blob, plus LCG noise: any result, no panic.
        let good = encode(&random_entries()[..8], true);
        for i in 0..good.len() {
            for b in [0x00, 0x01, 0x7F, 0x80, 0xFF] {
                let mut bad = good.clone();
                bad[i] = b;
                let _ = decode(&bad);
                let _ = decode(&bad[..i]);
            }
        }
        let mut s = 1u64;
        for _ in 0..2000 {
            let mut noise = vec![1u8];
            for _ in 0..40 {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                noise.push((s >> 56) as u8);
            }
            let _ = decode(&noise);
        }
    }

    // Checks model.rs: the system column table and its rollup kinds agree.
    #[test]
    fn sys_kinds_match_columns() {
        let mut used = [false; NS];
        for (i, kind) in SYS_KIND.iter().enumerate() {
            match *kind {
                Kind::Avg(Some(p)) => {
                    assert_eq!(SYS_COLS[p], format!("{}_pk", SYS_COLS[i]));
                    assert_eq!(SYS_KIND[p], Kind::Peak);
                    assert!(!used[p], "{} has two owners", SYS_COLS[p]);
                    used[p] = true;
                }
                Kind::Peak => assert!(SYS_COLS[i].ends_with("_pk")),
                _ => assert!(!SYS_COLS[i].ends_with("_pk")),
            }
        }
        // These are the peaks of several sums together.
        for (pk, sums) in [
            ("disk_pk", &["disk_r", "disk_w"][..]),
            ("net_pk", &["net_rx", "net_tx"]),
            ("power_pk", &["e_cpu", "e_gpu", "e_est", "e_loss"]),
        ] {
            let col = |name| SYS_COLS.iter().position(|c| *c == name).unwrap();
            for sum in sums {
                assert_eq!(SYS_KIND[col(*sum)], Kind::Sum, "{sum}");
            }
            let p = col(pk);
            assert_eq!(SYS_KIND[p], Kind::Peak);
            assert!(!used[p], "{pk} has two owners");
            used[p] = true;
        }
        for (i, kind) in SYS_KIND.iter().enumerate() {
            assert_eq!(*kind == Kind::Peak, used[i], "{}", SYS_COLS[i]);
        }
    }

    #[test]
    fn use_of_devices() {
        let of = |dev, secs, apps: &[(u32, u64, u64)]| DevUse {
            dev,
            secs,
            apps: apps.to_vec(),
        };
        let all = [
            of(3, 60, &[(0, 5, 0), (7, 0, u64::MAX), (300, 4096, 512)]),
            of(4, 1, &[]),
        ];
        let bytes = encode_use(&all);
        assert_eq!(decode_use(&bytes), Ok(all.to_vec()));
        assert_eq!(use_of(&bytes, 3), Some(all[0].clone()));
        // Known, and nothing used it; that is not the same as not known.
        assert_eq!(use_of(&bytes, 4), Some(all[1].clone()));
        assert_eq!(use_of(&bytes, 5), None);
        assert!(encode_use(&[]).is_empty());
        assert_eq!(use_of(&[], 3), None);
        assert_eq!(
            encode_use(&[of(3, 1, &[(9, 0, 0)])]),
            encode_use(&[of(3, 1, &[])])
        );

        for len in 1..bytes.len() {
            assert_eq!(
                decode_use(&bytes[..len]),
                Err(PackError::Truncated),
                "{len}"
            );
        }
        assert_eq!(decode_use(&[9, 1]), Err(PackError::Version(9)));
        // A count far above what there is.
        let huge = [&[VERSION][..], &[0xFF; 9], &[1]].concat();
        assert!(decode_use(&huge).is_err());
    }
}
