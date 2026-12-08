//! Vorbis packet lengths, from the Vorbis I specification (Xiph.Org Foundation, 2020-07-04).
//!
//! A Vorbis audio packet does not say how many samples it decodes to. The decoder returns the
//! samples from the centre of the previous packet's window to the centre of its own (§4.3.8): a
//! quarter of each of the two block sizes, and nothing for the first packet. A packet's block size
//! is its mode's (§4.3.1), and the modes are the last part of the setup header (§4.2.4), after the
//! codebooks, floors, residues and mappings: [`VorbisBlocks`] reads past those to the modes.

/// The block sizes of a Vorbis stream's packets: `blocksize_0` and `blocksize_1` from the
/// identification header (§4.2.2) and each mode's block flag from the setup header (§4.2.4).
#[derive(Debug)]
pub struct VorbisBlocks {
    /// The stream's sample rate.
    pub rate: u32,
    /// The short and the long block size.
    sizes: [u32; 2],
    /// Each mode's block flag: whether it uses the long block.
    long: Vec<bool>,
}

impl VorbisBlocks {
    /// From the identification and setup headers; `None` when either does not read to its end (the
    /// setup header's framing bit).
    pub fn parse(id: &[u8], setup: &[u8]) -> Option<Self> {
        // after the packet type and `vorbis`: version (4 bytes), channels (1), rate (4), three
        // bitrates (12), the two block sizes as powers of two (4 bits each)
        let id = id.strip_prefix(b"\x01vorbis")?;
        let channels = u32::from(*id.get(4)?);
        let rate = u32::from_le_bytes(id.get(5..9)?.try_into().ok()?);
        let exponents = *id.get(21)?;
        let (short, long) = (u32::from(exponents & 15), u32::from(exponents >> 4));
        if channels == 0 || rate == 0 || !(6..=13).contains(&short) || !(short..=13).contains(&long) {
            return None;
        }
        let sizes = [1 << short, 1 << long];
        let mut r = Bits::new(setup.strip_prefix(b"\x05vorbis")?);
        for _ in 0..r.read(8)? + 1 {
            skip_codebook(&mut r)?;
        }
        // time domain transforms: placeholders, each zero
        for _ in 0..r.read(6)? + 1 {
            if r.read(16)? != 0 {
                return None;
            }
        }
        for _ in 0..r.read(6)? + 1 {
            match r.read(16)? {
                0 => skip_floor0(&mut r)?,
                1 => skip_floor1(&mut r)?,
                _ => return None,
            }
        }
        for _ in 0..r.read(6)? + 1 {
            if r.read(16)? > 2 {
                return None;
            }
            skip_residue(&mut r)?;
        }
        let mappings = r.read(6)? + 1;
        for _ in 0..mappings {
            skip_mapping(&mut r, channels)?;
        }
        let mut modes = Vec::new();
        for _ in 0..r.read(6)? + 1 {
            let block_flag = r.read(1)? == 1;
            let (window, transform, mapping) = (r.read(16)?, r.read(16)?, r.read(8)?);
            if window != 0 || transform != 0 || mapping >= mappings {
                return None;
            }
            modes.push(block_flag);
        }
        (r.read(1)? == 1).then_some(Self { rate, sizes, long: modes })
    }

    /// The block size of the packet that starts with `head` (§4.3.1): its mode's. `None` for an
    /// empty packet, a header packet, or a mode the setup header does not have.
    pub fn block_size(&self, head: &[u8]) -> Option<u32> {
        let first = u32::from(*head.first()?);
        if first & 1 != 0 {
            return None;
        }
        // the mode number follows the packet type bit; there are at most 64 modes, so it ends
        // within the first byte
        let bits = ilog(u32::try_from(self.long.len()).ok()?.saturating_sub(1));
        let mode = (first >> 1) & ((1 << bits) - 1);
        let long = *self.long.get(usize::try_from(mode).ok()?)?;
        Some(self.sizes[usize::from(long)])
    }
}

/// The samples each packet stands for, from the packets' block sizes in stream order (§4.3.8): a
/// quarter of the previous packet's block plus a quarter of its own. The first packet returns
/// nothing, but stands for half its block, as if the block before it were as long: ffmpeg stamps it
/// that much before the second, and stores that half block as the track's `CodecDelay`. A packet
/// whose block size is unknown has no known length, nor has the packet after it.
pub fn packet_samples(blocks: impl IntoIterator<Item = Option<u32>>) -> impl Iterator<Item = Option<i64>> {
    let mut prev: Option<Option<u32>> = None;
    blocks.into_iter().map(move |block| {
        let n = prev.unwrap_or(block).zip(block).map(|(a, b)| i64::from(a / 4 + b / 4));
        prev = Some(block);
        n
    })
}

/// The bits a header packs from the least significant bit of each byte on (§2.1.4).
struct Bits<'a> {
    data: &'a [u8],
    /// Position in bits.
    at: u64,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    /// The next `n` (at most 32) bits as an unsigned number; `None` past the end.
    fn read(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for k in 0..n.min(32) {
            let byte = *self.data.get(usize::try_from(self.at / 8).ok()?)?;
            v |= u32::from(byte >> (self.at % 8) & 1) << k;
            self.at += 1;
        }
        Some(v)
    }

    /// Skips `n` bits; `None` when fewer are left.
    fn skip(&mut self, n: u64) -> Option<()> {
        let end = self.at.checked_add(n)?;
        (end <= (self.data.len() as u64).saturating_mul(8)).then(|| self.at = end)
    }
}

/// The number of bits in `x` (§9.2.1).
fn ilog(x: u32) -> u32 {
    u32::BITS - x.leading_zeros()
}

/// The greatest `v` whose `dimensions`th power is at most `entries` (§9.2.3); `None` for no dimensions.
fn lookup1_values(entries: u32, dimensions: u32) -> Option<u64> {
    if dimensions == 0 {
        return None;
    }
    let fits = |v: u64| v.checked_pow(dimensions).is_some_and(|p| p <= u64::from(entries));
    let mut v = f64::from(entries).powf(1.0 / f64::from(dimensions)) as u64;
    while v > 0 && !fits(v) {
        v -= 1;
    }
    while fits(v + 1) {
        v += 1;
    }
    Some(v)
}

/// Past one codebook (§3.2.1).
fn skip_codebook(r: &mut Bits) -> Option<()> {
    if r.read(24)? != 0x56_4342 {
        return None;
    }
    let dimensions = r.read(16)?;
    let entries = r.read(24)?;
    if r.read(1)? == 1 {
        // ordered: runs of entries of one length, each length one longer than the last
        r.read(5)?;
        let mut entry = 0u32;
        while entry < entries {
            entry = entry.checked_add(r.read(ilog(entries - entry))?)?;
        }
        if entry > entries {
            return None;
        }
    } else if r.read(1)? == 1 {
        // sparse: a flag per entry, and the length of each used one
        for _ in 0..entries {
            if r.read(1)? == 1 {
                r.read(5)?;
            }
        }
    } else {
        r.skip(u64::from(entries) * 5)?;
    }
    match r.read(4)? {
        0 => {}
        lookup @ (1 | 2) => {
            // minimum and delta value
            r.skip(64)?;
            let bits = r.read(4)? + 1;
            r.read(1)?;
            let values = if lookup == 1 { lookup1_values(entries, dimensions)? } else { u64::from(entries) * u64::from(dimensions) };
            r.skip(values.checked_mul(u64::from(bits))?)?;
        }
        _ => return None,
    }
    Some(())
}

/// Past a floor of type 0 after its type (§6.2.1).
fn skip_floor0(r: &mut Bits) -> Option<()> {
    // order, rate, bark map size, amplitude bits and offset
    r.skip(8 + 16 + 16 + 6 + 8)?;
    let books = r.read(4)? + 1;
    r.skip(u64::from(books) * 8)
}

/// Past a floor of type 1 after its type (§7.2.2).
fn skip_floor1(r: &mut Bits) -> Option<()> {
    let partitions = r.read(5)?;
    let classes = (0..partitions).map(|_| r.read(4)).collect::<Option<Vec<u32>>>()?;
    let mut dimensions = Vec::new();
    for _ in 0..classes.iter().max().map_or(0, |&c| c + 1) {
        dimensions.push(u64::from(r.read(3)? + 1));
        let subclasses = r.read(2)?;
        if subclasses != 0 {
            // master book
            r.read(8)?;
        }
        r.skip(8 << subclasses)?;
    }
    // multiplier
    r.read(2)?;
    let range_bits = r.read(4)?;
    let values = classes.iter().map(|&c| dimensions.get(usize::try_from(c).ok()?).copied()).sum::<Option<u64>>()?;
    r.skip(values * u64::from(range_bits))
}

/// Past a residue after its type (§8.6.1).
fn skip_residue(r: &mut Bits) -> Option<()> {
    // begin, end and partition size
    r.skip(3 * 24)?;
    let classifications = r.read(6)? + 1;
    // class book
    r.read(8)?;
    let mut books = 0u64;
    for _ in 0..classifications {
        let low = r.read(3)?;
        let high = if r.read(1)? == 1 { r.read(5)? } else { 0 };
        books += u64::from((high << 3 | low).count_ones());
    }
    r.skip(books * 8)
}

/// Past a mapping of a stream of `channels` channels (§4.2.4).
fn skip_mapping(r: &mut Bits, channels: u32) -> Option<()> {
    if r.read(16)? != 0 {
        return None;
    }
    let submaps = if r.read(1)? == 1 { r.read(4)? + 1 } else { 1 };
    if r.read(1)? == 1 {
        // coupling steps: a magnitude and an angle channel each
        let steps = r.read(8)? + 1;
        r.skip(u64::from(steps) * 2 * u64::from(ilog(channels - 1)))?;
    }
    if r.read(2)? != 0 {
        return None;
    }
    if submaps > 1 {
        r.skip(u64::from(channels) * 4)?;
    }
    // per submap: an unused time configuration, a floor and a residue
    r.skip(u64::from(submaps) * 24)
}
