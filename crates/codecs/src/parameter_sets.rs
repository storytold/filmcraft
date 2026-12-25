//! H.264 / HEVC parameter sets of Annex B streams (AVI, MPEG-TS and PS) that do not repeat them in
//! front of every key picture: a stream copied out of an MP4 may carry them once, in front of its
//! first picture. A decoder that starts at a later key picture is given the ones in force there.
//!
//! Only key pictures are searched. Sets that change in another picture, and that the next key
//! picture does not repeat, are missed: a decoder started there gets the older ones, and can give a
//! wrong picture where it would have failed without them.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use craft_video::hevc::decode::params::parse_ptl;
use filmcraft_bitstream::{BitReader, annexb_nals, unescape_rbsp};

use crate::{CodecError, Result};

/// Bytes read at the start of an earlier key picture: its parameter sets come before its slices.
pub(crate) const HEAD_BYTES: usize = 16 << 10;
/// Most bytes the searches of one stream may read and keep. At 16 KiB a key picture that is over
/// 9 hours of 2-second GOPs, but about 9 minutes of all-intra video at 30 fps. Past it only the
/// pictures read so far and the first one count: in a file joined from several streams a decoder
/// started there can get the sets of another part, and give a wrong picture without an error.
const MAX_SEARCH_BYTES: usize = 256 << 20;

/// Which parameter set a NAL unit is: its type (VPS, SPS and PPS in the order a decoder needs
/// them) and its id.
type Id = (u8, u32);
/// Parameter set NAL units.
type Sets = BTreeMap<Id, Arc<[u8]>>;

/// The key pictures searched so far.
#[derive(Default)]
struct Searched {
    /// The sets each one carries itself. Kept as soon as it is read, so a search that is cancelled
    /// or fails goes on from there, and none is read twice.
    own: BTreeMap<usize, Arc<Sets>>,
    /// Bytes read and kept.
    bytes: usize,
    /// Whether the log says that the limit was reached.
    warned: bool,
}

/// The parameter sets of one Annex B stream, looked up as decoders start.
pub(crate) struct ParameterSets {
    hevc: bool,
    /// [`MAX_SEARCH_BYTES`].
    max_bytes: usize,
    searched: Mutex<Searched>,
}

impl ParameterSets {
    pub(crate) fn new(hevc: bool) -> Self {
        Self::with_limit(hevc, MAX_SEARCH_BYTES)
    }

    pub(crate) fn with_limit(hevc: bool, max_bytes: usize) -> Self {
        Self { hevc, max_bytes, searched: Mutex::default() }
    }

    fn nal_type(&self, nal: &[u8]) -> Option<u8> {
        nal.first().map(|h| if self.hevc { (h >> 1) & 0x3F } else { h & 0x1F })
    }

    fn is_slice(&self, nal: &[u8]) -> bool {
        self.nal_type(nal).is_some_and(|t| if self.hevc { t < 32 } else { (1..=5).contains(&t) })
    }

    /// The parameter set `nal` is; `None` for another NAL unit, an unreadable or impossible id, or
    /// a set of another HEVC layer than the base one (the decoder skips those, and an id of theirs
    /// may be one of the base layer's too).
    fn id_of(&self, nal: &[u8]) -> Option<Id> {
        let kind = self.nal_type(nal)?;
        // nuh_layer_id: the last bit of the first byte and the first five of the second
        if self.hevc && nal.first()? & 1 | nal.get(1)? >> 3 != 0 {
            return None;
        }
        // the id is near the start: past the profile, tier and level in an HEVC SPS
        let rbsp = unescape_rbsp(nal.get(if self.hevc { 2 } else { 1 }..nal.len().min(256))?);
        let mut r = BitReader::new(&rbsp);
        let (id, ids) = match (self.hevc, kind) {
            (false, 7) => {
                r.skip(24).ok()?; // profile, constraints, level
                (r.read_ue().ok()?, 32)
            }
            (false, 8) => (r.read_ue().ok()?, 256),
            (true, 32) => (r.read_bits(4).ok()?, 16),
            (true, 33) => {
                r.skip(4).ok()?; // VPS id
                let sub_layers = r.read_bits(3).ok()?;
                r.skip(1).ok()?;
                parse_ptl(&mut r, true, sub_layers).ok()?;
                (r.read_ue().ok()?, 16)
            }
            (true, 34) => (r.read_ue().ok()?, 64),
            _ => return None,
        };
        (id < ids).then_some((kind, id))
    }

    /// The parameter sets in `unit`. `None`: `unit` is only the `cut` start of an access unit and
    /// ends before its first slice, so there may be more.
    fn sets_in(&self, unit: &[u8], cut: bool) -> Option<Sets> {
        let nals = annexb_nals(unit);
        let end = nals.iter().position(|n| self.is_slice(n));
        if cut && end.is_none() {
            return None;
        }
        Some(nals.iter().take(end.unwrap_or(nals.len())).filter_map(|n| Some((self.id_of(n)?, Arc::from(*n)))).collect())
    }

    /// Whether `sets` hold both an SPS and a PPS: a decoder can start with them alone (neither
    /// codec's decoder needs the VPS).
    fn complete(&self, sets: &Sets) -> bool {
        let (sps, pps) = if self.hevc { (33, 34) } else { (7, 8) };
        let has = |t| sets.keys().any(|(kind, _)| *kind == t);
        has(sps) && has(pps)
    }

    /// `data`, the access unit of key picture `key`, as the first one of a decoder. It comes back
    /// untouched when it carries an SPS and a PPS, or when no earlier picture has any. Otherwise the
    /// ones in force go in front, for each id the latest: from the key pictures back to the nearest
    /// one that carries an SPS and a PPS, then, for ids none of these has, from the first picture.
    ///
    /// `key_before(i)`: the last key picture before sample `i`. `read(i, max)`: sample `i`, or at
    /// least its first `max` bytes.
    pub(crate) fn start(
        &self,
        key: usize,
        data: Vec<u8>,
        key_before: impl Fn(usize) -> Option<usize>,
        read: impl Fn(usize, usize) -> Result<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        if key == 0 || self.complete(&self.sets_in(&data, false).unwrap_or_default()) {
            return Ok(data);
        }
        let sets = self.in_force_before(key, key_before, read)?;
        let mut out = Vec::with_capacity(data.len() + sets.values().map(|n| n.len() + 4).sum::<usize>());
        for nal in sets.values() {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
        out.extend_from_slice(&data);
        Ok(out)
    }

    fn in_force_before(&self, key: usize, key_before: impl Fn(usize) -> Option<usize>, read: impl Fn(usize, usize) -> Result<Vec<u8>>) -> Result<Sets> {
        let mut sets = Sets::new();
        let mut take = |own: &Sets| {
            for (id, nal) in own {
                sets.entry(*id).or_insert_with(|| nal.clone());
            }
        };
        let mut at = key;
        while let Some(k) = key_before(at).filter(|&k| 0 < k && k < at) {
            at = k;
            let Some(own) = self.own_sets(k, &read)? else { continue };
            take(&own);
            if self.complete(&own) {
                break;
            }
        }
        match self.own_sets(0, &read) {
            Ok(own) => own.iter().for_each(|own| take(own)),
            Err(CodecError::Cancelled) => return Err(CodecError::Cancelled),
            // a damaged first picture must not cost the pictures that can do without it
            Err(e) if self.complete(&sets) => log::debug!("parameter sets: the first picture can't be read: {e}"),
            Err(e) => return Err(e),
        }
        Ok(sets)
    }

    /// The sets key picture `k` carries, read once. `None`: past [`MAX_SEARCH_BYTES`] no more
    /// pictures are read (the first one always is).
    fn own_sets(&self, k: usize, read: impl Fn(usize, usize) -> Result<Vec<u8>>) -> Result<Option<Arc<Sets>>> {
        if filmcraft_media::cancel::cancelled() {
            return Err(CodecError::Cancelled);
        }
        {
            let mut searched = self.searched.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(own) = searched.own.get(&k) {
                return Ok(Some(own.clone()));
            }
            if k > 0 && searched.bytes >= self.max_bytes {
                if !searched.warned {
                    searched.warned = true;
                    log::warn!("parameter sets: no more key pictures are searched after {}, a joined stream may decode wrongly past them", searched.own.len());
                }
                return Ok(None);
            }
        }
        // read without the lock: another decoder's start does not wait for a slow drive
        let head = read(k, HEAD_BYTES)?;
        let mut bytes = head.len();
        let own = match self.sets_in(&head, true) {
            Some(own) => own,
            None => {
                let whole = read(k, usize::MAX)?;
                bytes = bytes.saturating_add(whole.len());
                self.sets_in(&whole, false).unwrap_or_default()
            }
        };
        let kept: usize = 128 + own.values().map(|n| n.len() + 64).sum::<usize>();
        let own = Arc::new(own);
        let mut searched = self.searched.lock().unwrap_or_else(PoisonError::into_inner);
        searched.bytes = searched.bytes.saturating_add(bytes).saturating_add(kept);
        searched.own.insert(k, own.clone());
        Ok(Some(own))
    }
}
