//! Fragmentation (§5.4).
//!
//! A frame longer than the MTU is sent as several frames that keep the
//! original 9-byte header (length rewritten), toggle bit 0x80 of the opcode
//! group, and prefix the chunk with one marker byte holding a 1-based index
//! and the total count in its two nibbles. The operations are confirmed; the
//! nibble order is inferred, so it is a parameter ([`FragmentLayout`]).

use crate::frame::{Frame, FLAG_FRAGMENT, OVERHEAD};
use std::collections::BTreeMap;
use std::fmt;

/// Order of the nibbles in the fragment marker byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FragmentLayout {
    /// `(index << 4) | total`, index 1-based (the doc's reading).
    #[default]
    IndexTotal,
    /// `(total << 4) | index`, index 1-based.
    TotalIndex,
}

impl FragmentLayout {
    pub fn marker(self, index: u8, total: u8) -> u8 {
        match self {
            FragmentLayout::IndexTotal => (index << 4) | (total & 0x0F),
            FragmentLayout::TotalIndex => (total << 4) | (index & 0x0F),
        }
    }

    /// `(index, total)` from a marker byte.
    pub fn parse(self, marker: u8) -> (u8, u8) {
        let (hi, lo) = (marker >> 4, marker & 0x0F);
        match self {
            FragmentLayout::IndexTotal => (hi, lo),
            FragmentLayout::TotalIndex => (lo, hi),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FragError {
    /// `max_frame_len` leaves no room for payload.
    MtuTooSmall(usize),
    /// More than 15 fragments would be needed.
    TooManyFragments(usize),
    /// A fragment frame with no marker byte.
    MissingMarker,
    /// Marker values that make no sense (index 0, index > total, ...).
    BadMarker { marker: u8, index: u8, total: u8 },
    /// A fragment whose total disagrees with earlier ones of the same opcode.
    TotalChanged { was: u8, now: u8 },
}

impl fmt::Display for FragError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FragError::MtuTooSmall(n) => {
                write!(f, "max frame length {n} leaves no room for payload")
            }
            FragError::TooManyFragments(n) => {
                write!(f, "{n} fragments needed, at most 15 fit the marker")
            }
            FragError::MissingMarker => write!(f, "fragment frame without marker byte"),
            FragError::BadMarker {
                marker,
                index,
                total,
            } => {
                write!(
                    f,
                    "bad fragment marker {marker:02X} (index {index}, total {total})"
                )
            }
            FragError::TotalChanged { was, now } => {
                write!(f, "fragment total changed from {was} to {now}")
            }
        }
    }
}

impl std::error::Error for FragError {}

/// Split `frame` so that every resulting frame encodes to at most
/// `max_frame_len` bytes. A frame that already fits is returned unchanged.
pub fn split(
    frame: &Frame,
    max_frame_len: usize,
    layout: FragmentLayout,
) -> Result<Vec<Frame>, FragError> {
    if frame.encoded_len() <= max_frame_len {
        return Ok(vec![frame.clone()]);
    }
    let room = max_frame_len.saturating_sub(OVERHEAD + 1);
    if room == 0 {
        return Err(FragError::MtuTooSmall(max_frame_len));
    }
    let chunks: Vec<&[u8]> = frame.payload.chunks(room).collect();
    if chunks.len() > 15 {
        return Err(FragError::TooManyFragments(chunks.len()));
    }
    let total = chunks.len() as u8;
    Ok(chunks
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let mut payload = Vec::with_capacity(c.len() + 1);
            payload.push(layout.marker(i as u8 + 1, total));
            payload.extend_from_slice(c);
            Frame {
                b4: frame.b4,
                b5: frame.b5,
                function_type: frame.function_type,
                opcode: [frame.opcode[0] ^ FLAG_FRAGMENT, frame.opcode[1]],
                payload,
            }
        })
        .collect())
}

/// Fragments of one opcode collected so far: total count, chunks by index,
/// and the first fragment (for its header).
type Partial = (u8, BTreeMap<u8, Vec<u8>>, Frame);

/// Collects fragments and yields the reassembled frame.
#[derive(Debug, Default)]
pub struct Reassembler {
    layout: FragmentLayout,
    // keyed by raw opcode of the fragments
    pending: BTreeMap<[u8; 2], Partial>,
}

impl Reassembler {
    pub fn new(layout: FragmentLayout) -> Self {
        Reassembler {
            layout,
            pending: BTreeMap::new(),
        }
    }

    /// Feed one frame. Non-fragment frames pass straight through. Returns the
    /// complete frame once every fragment has arrived.
    pub fn feed(&mut self, frame: Frame) -> Result<Option<Frame>, FragError> {
        if !frame.is_fragment() {
            return Ok(Some(frame));
        }
        let (&marker, chunk) = frame
            .payload
            .split_first()
            .ok_or(FragError::MissingMarker)?;
        let (index, total) = self.layout.parse(marker);
        if index == 0 || total == 0 || index > total {
            return Err(FragError::BadMarker {
                marker,
                index,
                total,
            });
        }
        let key = frame.opcode;
        let entry = self
            .pending
            .entry(key)
            .or_insert_with(|| (total, BTreeMap::new(), frame.clone()));
        if entry.0 != total {
            let was = entry.0;
            self.pending.remove(&key);
            return Err(FragError::TotalChanged { was, now: total });
        }
        entry.1.insert(index, chunk.to_vec());
        if entry.1.len() < total as usize {
            return Ok(None);
        }
        let (_, parts, first) = self.pending.remove(&key).expect("entry exists");
        let payload: Vec<u8> = parts.into_values().flatten().collect();
        Ok(Some(Frame {
            b4: first.b4,
            b5: first.b5,
            function_type: first.function_type,
            opcode: [first.opcode[0] & !FLAG_FRAGMENT, first.opcode[1]],
            payload,
        }))
    }

    /// Opcodes with fragments still missing.
    pub fn incomplete(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn big() -> Frame {
        Frame::request(0x0F, 0x0200, (0..200u8).collect(), true)
    }

    #[test]
    fn small_frame_not_split() {
        let f = Frame::request(1, 1, vec![1, 2], false);
        assert_eq!(split(&f, 100, FragmentLayout::IndexTotal).unwrap(), vec![f]);
    }

    #[test]
    fn split_round_trip_both_layouts() {
        for layout in [FragmentLayout::IndexTotal, FragmentLayout::TotalIndex] {
            let f = big();
            let parts = split(&f, 64, layout).unwrap();
            assert_eq!(parts.len(), 4); // 53 bytes of payload per part
            for p in &parts {
                assert!(p.encoded_len() <= 64);
                assert!(p.is_fragment());
                assert!(p.is_encrypted());
            }
            assert_eq!(layout.parse(parts[0].payload[0]), (1, 4));
            assert_eq!(layout.parse(parts[3].payload[0]), (4, 4));
            // deliver out of order, through the encoder and parser
            let mut r = Reassembler::new(layout);
            let order = [2usize, 0, 3, 1];
            let mut out = None;
            for (n, &i) in order.iter().enumerate() {
                let wire = parts[i].encode();
                let got = r.feed(Frame::parse(&wire).unwrap()).unwrap();
                if n < 3 {
                    assert!(got.is_none());
                } else {
                    out = got;
                }
            }
            assert_eq!(out.unwrap(), f);
            assert_eq!(r.incomplete(), 0);
        }
    }

    #[test]
    fn marker_examples() {
        assert_eq!(FragmentLayout::IndexTotal.marker(1, 3), 0x13);
        assert_eq!(FragmentLayout::TotalIndex.marker(1, 3), 0x31);
    }

    #[test]
    fn errors() {
        assert_eq!(
            split(&big(), OVERHEAD + 1, FragmentLayout::IndexTotal),
            Err(FragError::MtuTooSmall(11))
        );
        assert!(matches!(
            split(&big(), OVERHEAD + 2, FragmentLayout::IndexTotal),
            Err(FragError::TooManyFragments(_))
        ));
        let mut r = Reassembler::new(FragmentLayout::IndexTotal);
        let mut f = Frame::request(1, 0x0021, vec![0x03], false);
        f.opcode[0] |= FLAG_FRAGMENT;
        assert!(matches!(
            r.feed(f.clone()),
            Err(FragError::BadMarker { .. })
        ));
        f.payload = vec![];
        assert_eq!(r.feed(f.clone()), Err(FragError::MissingMarker));
        f.payload = vec![0x12, 1];
        assert_eq!(r.feed(f.clone()), Ok(None));
        f.payload = vec![0x23, 1];
        assert_eq!(r.feed(f), Err(FragError::TotalChanged { was: 2, now: 3 }));
    }

    #[test]
    fn passthrough() {
        let f = Frame::request(1, 1, vec![1], false);
        let mut r = Reassembler::new(FragmentLayout::IndexTotal);
        assert_eq!(r.feed(f.clone()).unwrap(), Some(f));
    }
}
