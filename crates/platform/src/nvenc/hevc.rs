//! What is specific to HEVC in the NVENC backend (safe code): the level codes, and the `hvcC`
//! record built from the parameter sets the encoder wrote.
//!
//! Main (8-bit) and Main 10 (10-bit) are both written; the caller says which it asked the encoder for
//! and the record is refused if the SPS says otherwise.
//!
//! Nothing in the record is invented: the profile, tier, compatibility flags, level, chroma format,
//! bit depths and temporal layers come from the SPS (parsed with `craft_video::hevc::decode`), and the 48
//! general constraint flags and `sps_temporal_id_nesting_flag` are read from the SPS bits that carry
//! them (`parse_ptl` skips the flags and `Sps` does not keep the nesting flag). The array
//! completeness flags are 1 and the parameter sets are only in the record, never in the samples
//! (the `hvc1` sample entry).

use craft_video::hevc::decode::params::Sps;
use filmcraft_bitstream::unescape_rbsp;
use filmcraft_isobmff::{HevcConfig, HevcNalArray};

use super::{Codec, nal_type};

/// `NV_ENC_LEVEL_HEVC_*` for a level × 10 (4.1 is 41): HEVC levels are numbered `level × 30`.
/// `None` for a number that is not an HEVC level.
pub fn level_code(level_x10: u8) -> Option<u8> {
    matches!(level_x10, 10 | 20 | 21 | 30 | 31 | 40 | 41 | 50 | 51 | 52 | 60 | 61 | 62).then(|| level_x10.saturating_mul(3))
}

/// The lowest HEVC level (× 10) whose **Main tier** limits take `width × height` pictures at `fps`
/// and a peak bitrate (and, with the one-second VBV buffer, a CPB) of `max_kbps` (H.265 Table A.8,
/// Main / Main 10 profiles: `MaxLumaPs`, `MaxLumaSr`, `MaxBR`, and pictures no wider or taller than
/// `sqrt(8 × MaxLumaPs)`). `None` when no Main tier level does (the encoder then chooses).
pub fn main_tier_level(width: u32, height: u32, fps: (u32, u32), max_kbps: u32) -> Option<u8> {
    // (level × 10, MaxLumaPs, MaxLumaSr, Main tier MaxBR = MaxCPB in kbit/s)
    const LEVELS: [(u8, u64, u64, u64); 13] = [
        (10, 36_864, 552_960, 128),
        (20, 122_880, 3_686_400, 1_500),
        (21, 245_760, 7_372_800, 3_000),
        (30, 552_960, 16_588_800, 6_000),
        (31, 983_040, 33_177_600, 10_000),
        (40, 2_228_224, 66_846_720, 12_000),
        (41, 2_228_224, 133_693_440, 20_000),
        (50, 8_912_896, 267_386_880, 25_000),
        (51, 8_912_896, 534_773_760, 40_000),
        (52, 8_912_896, 1_069_547_520, 60_000),
        (60, 35_651_584, 1_069_547_520, 60_000),
        (61, 35_651_584, 2_139_095_040, 120_000),
        (62, 35_651_584, 4_278_190_080, 240_000),
    ];
    if fps.1 == 0 {
        return None;
    }
    let ps = u64::from(width).checked_mul(u64::from(height))?;
    // luma samples per second, rounded up
    let sr = ps.checked_mul(u64::from(fps.0))?.div_ceil(u64::from(fps.1));
    let side = u64::from(width.max(height));
    LEVELS
        .iter()
        .find(|(_, max_ps, max_sr, max_br)| {
            // side² ≤ 8 × MaxLumaPs: the dimension limit without a square root
            ps <= *max_ps && sr <= *max_sr && u64::from(max_kbps) <= *max_br && side.saturating_mul(side) <= max_ps.saturating_mul(8)
        })
        .map(|(l, ..)| *l)
}

/// Bytes of the SPS RBSP before the general profile / tier / level record: `sps_video_parameter_set_id`,
/// `sps_max_sub_layers_minus1` and `sps_temporal_id_nesting_flag` share the first one.
const PTL_START: usize = 1;
/// General profile space / tier / profile (1 byte), compatibility flags (4), constraint flags (6), level (1).
const PTL_LEN: usize = 12;

/// Index of the highest set bit of `data`, if any.
fn last_set_bit(data: &[u8]) -> Option<usize> {
    (0..data.len() * 8).rev().find(|&i| data[i / 8] >> (7 - i % 8) & 1 == 1)
}

/// `data` with a zero bit inserted at `at` (bits from `at` on shift one place later).
fn insert_zero_bit(data: &[u8], at: usize) -> Vec<u8> {
    // Every source bit lands at its own index, or one later from `at` on; the output bit at
    // `at` itself is never written (the buffer starts zeroed), which is the inserted zero.
    let mut out = vec![0u8; data.len() + 1];
    for i in 0..data.len() * 8 {
        let dst = if i < at { i } else { i + 1 };
        out[dst / 8] |= (data[i / 8] >> (7 - i % 8) & 1) << (7 - dst % 8);
    }
    out
}

/// A bounds-checked MSB-first bit reader for the SPS walker below: every read past the end
/// (or a `ue(v)` with more than 31 leading zeros) is `None`, never a fabricated value.
struct Walker<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Walker<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.pos / 8)?;
        let v = u32::from(byte >> (7 - self.pos % 8) & 1);
        self.pos += 1;
        Some(v)
    }

    fn bits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.bit()? == 1)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.bits(n)?;
        Some(())
    }
}

/// Skip `profile_tier_level` (general PTL, sub-layer presence flags, reserved pairs, sub-layer PTLs).
fn walk_ptl(r: &mut Walker<'_>, max_sub: usize) -> Option<()> {
    // profile_tier_level: general PTL, sub-layer presence flags, reserved pairs, sub-layer PTLs
    r.skip(2 + 1 + 5 + 32 + 48 + 8)?;
    let (mut sub_profile, mut sub_level) = ([false; 7], [false; 7]);
    for i in 0..max_sub.min(7) {
        sub_profile[i] = r.flag()?;
        sub_level[i] = r.flag()?;
    }
    // reserved_zero_2bits pairs fill up to eight sub-layers, but only when there is at
    // least one sub-layer: with max_sub == 0 the syntax has no reserved loop at all.
    if max_sub > 0 {
        for _ in max_sub..8 {
            r.bits(2)?;
        }
    }
    for i in 0..max_sub {
        if sub_profile.get(i).copied().unwrap_or(false) {
            r.skip(2 + 1 + 5 + 32 + 48)?;
        }
        if sub_level.get(i).copied().unwrap_or(false) {
            r.bits(8)?;
        }
    }
    Some(())
}

/// Walk the short-term reference picture sets. The DeltaPoc lists (negatives, then
/// positives) are kept so a set predicted from an earlier one
/// (`inter_ref_pic_set_prediction_flag`) counts and shifts its entries the same way
/// the syntax derives them.
fn walk_st_rps(r: &mut Walker<'_>) -> Option<()> {
    // Short-term reference picture sets: the DeltaPoc lists (negatives, then positives) are
    // kept so a set predicted from an earlier one (inter_ref_pic_set_prediction_flag) counts
    // and shifts its entries the same way the syntax derives them.
    let num_st = r.ue()? as usize;
    let mut sets: Vec<(Vec<i32>, Vec<i32>)> = Vec::new();
    for idx in 0..num_st {
        let inter = if idx > 0 { r.flag()? } else { false };
        if inter {
            sets.push(walk_st_rps_predicted(r, &sets)?);
        } else {
            let (nneg, npos) = (r.ue()?, r.ue()?);
            let (mut s0, mut s1) = (Vec::new(), Vec::new());
            let mut poc = 0i32;
            for _ in 0..nneg {
                // A ue(v) near u32::MAX must not overflow the signed POC arithmetic.
                let d = i32::try_from(r.ue()?).ok()?.checked_add(1)?;
                poc = poc.checked_sub(d)?;
                s0.push(poc);
                r.flag()?;
            }
            poc = 0;
            for _ in 0..npos {
                let d = i32::try_from(r.ue()?).ok()?.checked_add(1)?;
                poc = poc.checked_add(d)?;
                s1.push(poc);
                r.flag()?;
            }
            sets.push((s0, s1));
        }
    }
    Some(())
}

/// One predicted set (`inter_ref_pic_set_prediction_flag`): the previous set's DeltaPoc
/// lists shifted by `delta_rps`, keeping the entries the used/use_delta flags select.
fn walk_st_rps_predicted(r: &mut Walker<'_>, sets: &[(Vec<i32>, Vec<i32>)]) -> Option<(Vec<i32>, Vec<i32>)> {
    let sign = r.flag()?;
    // A ue(v) near u32::MAX must not overflow the signed POC arithmetic.
    let abs = i32::try_from(r.ue()?).ok()?.checked_add(1)?;
    let delta_rps = if sign { -abs } else { abs };
    let (rs0, rs1) = sets.last()?.clone();
    let n = rs0.len() + rs1.len();
    let (mut used, mut use_delta) = (Vec::new(), Vec::new());
    for _ in 0..=n {
        let u = r.flag()?;
        used.push(u);
        use_delta.push(if u { true } else { r.flag()? });
    }
    let shifted0: Vec<i32> = rs0.iter().map(|&d| d.checked_add(delta_rps)).collect::<Option<Vec<_>>>()?;
    let shifted1: Vec<i32> = rs1.iter().map(|&d| d.checked_add(delta_rps)).collect::<Option<Vec<_>>>()?;
    let (mut s0, mut s1) = (Vec::new(), Vec::new());
    for (j, &d) in shifted1.iter().enumerate().rev() {
        if d < 0 && use_delta[rs0.len() + j] {
            s0.push(d);
        }
    }
    if delta_rps < 0 && use_delta[n] {
        s0.push(delta_rps);
    }
    for (j, &d) in shifted0.iter().enumerate() {
        if d < 0 && use_delta[j] {
            s0.push(d);
        }
    }
    for (j, &d) in shifted0.iter().enumerate().rev() {
        if d > 0 && use_delta[j] {
            s1.push(d);
        }
    }
    if delta_rps > 0 && use_delta[n] {
        s1.push(delta_rps);
    }
    for (j, &d) in shifted1.iter().enumerate() {
        if d > 0 && use_delta[rs0.len() + j] {
            s1.push(d);
        }
    }
    Some((s0, s1))
}

/// Skip the VUI syntax to its end.
fn walk_vui(r: &mut Walker<'_>) -> Option<()> {
    if r.flag()? && r.bits(8)? == 255 {
        r.bits(16)?;
        r.bits(16)?;
    }
    if r.flag()? {
        r.flag()?;
    }
    if r.flag()? {
        r.bits(3)?;
        r.flag()?;
        if r.flag()? {
            r.bits(24)?;
        }
    }
    if r.flag()? {
        r.ue()?;
        r.ue()?;
    }
    r.flag()?;
    r.flag()?;
    r.flag()?;
    if r.flag()? {
        r.ue()?;
        r.ue()?;
        r.ue()?;
        r.ue()?;
    }
    if r.flag()? {
        r.bits(32)?;
        r.bits(32)?;
        if r.flag()? {
            r.ue()?;
        }
        if r.flag()? {
            return None; // HRD parameters present: not walked
        }
    }
    if r.flag()? {
        r.flag()?;
        r.flag()?;
        r.flag()?;
        r.ue()?;
        r.ue()?;
        r.ue()?;
        r.ue()?;
        r.ue()?;
    }
    Some(())
}

/// Walk from the conformance window to the sub-layer ordering information; returns the
/// `log2_max_pic_order_cnt_lsb` bit count the long-term sets below it are coded with.
fn walk_ordering(r: &mut Walker<'_>, max_sub: usize) -> Option<usize> {
    if r.flag()? {
        r.ue()?;
        r.ue()?;
        r.ue()?;
        r.ue()?;
    }
    r.ue()?;
    r.ue()?;
    let poc_lsb_bits = r.ue()? as usize + 4;
    let ordering_all = r.flag()?;
    for _ in (if ordering_all { 0 } else { max_sub })..=max_sub {
        r.ue()?;
        r.ue()?;
        r.ue()?;
    }
    for _ in 0..6 {
        r.ue()?;
    }
    Some(poc_lsb_bits)
}

/// The bit position of `sps_extension_present_flag` in `rbsp` (the SPS syntax walked to its
/// end), or `None` when the RBSP runs out first — a genuinely truncated SPS — or through a
/// part the walker does not skip (SPS scaling-list data, VUI HRD parameters), which this
/// tolerance therefore never applies to.
fn sps_extension_position(rbsp: &[u8]) -> Option<usize> {
    let mut r = Walker { data: rbsp, pos: 0 };
    r.bits(4)?;
    let max_sub = r.bits(3)? as usize;
    r.bit()?;
    walk_ptl(&mut r, max_sub)?;
    r.ue()?;
    let chroma = r.ue()?;
    if chroma == 3 {
        r.bit()?;
    }
    r.ue()?;
    r.ue()?;
    let poc_lsb_bits = walk_ordering(&mut r, max_sub)?;
    if r.flag()? && r.flag()? {
        return None; // scaling_list_data present: not walked
    }
    r.flag()?;
    r.flag()?;
    if r.flag()? {
        // pcm_enabled_flag
        r.bits(4)?;
        r.bits(4)?;
        r.ue()?;
        r.ue()?;
        r.flag()?;
    }
    walk_st_rps(&mut r)?;
    if r.flag()? {
        for _ in 0..r.ue()? {
            r.bits(poc_lsb_bits)?;
            r.flag()?;
        }
    }
    r.flag()?;
    r.flag()?;
    if r.flag()? {
        walk_vui(&mut r)?;
    }
    Some(r.pos)
}

/// The SPS of an Intel-media-driver stream (iHD), whose RBSP ends with `rbsp_trailing_bits`
/// where `sps_extension_present_flag` belongs: the strict parser reads the trailing one-bit
/// as that flag and runs off the end reading the extension flags byte that is not there.
///
/// Accepted only when the walker reaches the extension flag with exactly the trailing bits
/// (`1` then zeros to the byte end, at most 8 bits) remaining — the RBSP is complete — and
/// the strict parser then accepts the RBSP padded with one zero byte (the absent
/// extension-flags byte). A genuinely truncated SPS runs out in the walker first.
fn parse_sps_missing_extension_flag(rbsp: &[u8]) -> Option<Sps> {
    let pos = sps_extension_position(rbsp)?;
    let total = rbsp.len() * 8;
    if pos >= total || total - pos > 8 || rbsp[pos / 8] >> (7 - pos % 8) & 1 == 0 {
        return None;
    }
    if (pos + 1..total).any(|i| rbsp[i / 8] >> (7 - i % 8) & 1 == 1) {
        return None;
    }
    let mut padded = rbsp.to_vec();
    padded.push(0);
    Sps::parse(&padded).ok()
}

/// The bit spans and values of the `sps_max_dec_pic_buffering_minus1[i]` fields in an SPS
/// RBSP, walked to the sub-layer ordering information, or `None` when the RBSP runs out first.
///
/// The DPB helpers below have one production caller, the Linux VA-API encoder; on other
/// platforms only the tests here exercise them.
#[cfg(any(target_os = "linux", test))]
fn sps_dpb_spans(rbsp: &[u8]) -> Option<Vec<(usize, usize, u32)>> {
    let mut r = Walker { data: rbsp, pos: 0 };
    r.bits(4)?;
    let max_sub = r.bits(3)? as usize;
    r.bit()?;
    walk_ptl(&mut r, max_sub)?;
    r.ue()?;
    if r.ue()? == 3 {
        r.bit()?;
    }
    r.ue()?;
    r.ue()?;
    if r.flag()? {
        r.ue()?;
        r.ue()?;
        r.ue()?;
        r.ue()?;
    }
    r.ue()?;
    r.ue()?;
    r.ue()?;
    let all = r.flag()?;
    let mut spans = Vec::new();
    for _ in (if all { 0 } else { max_sub })..=max_sub {
        let start = r.pos;
        let value = r.ue()?;
        spans.push((start, r.pos - start, value));
        r.ue()?;
        r.ue()?;
    }
    Some(spans)
}

/// The SPS NAL unit with every `sps_max_dec_pic_buffering_minus1` raised to at least 4 (a
/// decoded picture buffer of five), everything else unchanged.
///
/// Both VA-API drivers derive the field from the single reference frame these encoders use
/// and signal 0 (a buffer of one picture). Software decoders accept that, but the VCN decoder
/// in Mesa radeonsi page-faults on the stream (it indexes the buffer the signalled size does
/// not have) and resets the GPU; libx265 signals 2 for the same shape and decodes everywhere.
/// Raising the signalled size changes no slice parsing: reference lists govern which pictures
/// are referenced, the buffer only bounds how many may be kept. An SPS the walker cannot read
/// is returned unchanged.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn raise_sps_dpb(nal: &[u8]) -> Vec<u8> {
    const MIN_DPB_MINUS1: u32 = 4;
    let Some(rbsp) = nal.get(2..).map(filmcraft_bitstream::unescape_rbsp) else { return nal.to_vec() };
    let Some(spans) = sps_dpb_spans(&rbsp) else { return nal.to_vec() };
    raise_dpb_spans(nal, &rbsp, &spans, MIN_DPB_MINUS1)
}

/// The `vps_max_dec_pic_buffering_minus1[i]` values of a VPS RBSP, walked like the SPS ones.
#[cfg(any(target_os = "linux", test))]
fn vps_dpb_spans(rbsp: &[u8]) -> Option<Vec<(usize, usize, u32)>> {
    let mut r = Walker { data: rbsp, pos: 0 };
    r.bits(4)?;
    r.bits(2)?;
    r.bits(6)?;
    let max_sub = r.bits(3)? as usize;
    r.bit()?;
    r.bits(16)?; // vps_reserved_0xffff_16bits, between the nesting flag and the PTL
    walk_ptl(&mut r, max_sub)?;
    let all = r.flag()?;
    let mut spans = Vec::new();
    for _ in (if all { 0 } else { max_sub })..=max_sub {
        let start = r.pos;
        let value = r.ue()?;
        spans.push((start, r.pos - start, value));
        r.ue()?;
        r.ue()?;
    }
    Some(spans)
}

/// The VPS NAL unit with every `vps_max_dec_pic_buffering_minus1` raised to at least
/// `floor_minus1`, so the stored pair stays legal (`sps_max_dec_pic_buffering_minus1[i]`
/// must not exceed the VPS value for the same sub-layer) after [`raise_sps_dpb`] lifts the
/// SPS. A VPS the walker cannot read is returned unchanged.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn raise_vps_dpb(nal: &[u8], floor_minus1: u32) -> Vec<u8> {
    let Some(rbsp) = nal.get(2..).map(filmcraft_bitstream::unescape_rbsp) else { return nal.to_vec() };
    let Some(spans) = vps_dpb_spans(&rbsp) else { return nal.to_vec() };
    raise_dpb_spans(nal, &rbsp, &spans, floor_minus1)
}

/// The `sps_max_dec_pic_buffering_minus1` values a (raised) SPS signals, per walked
/// sub-layer; `None` when the walker cannot read the SPS.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn sps_dpb_values(nal: &[u8]) -> Option<Vec<u32>> {
    let rbsp = nal.get(2..).map(filmcraft_bitstream::unescape_rbsp)?;
    sps_dpb_spans(&rbsp).map(|spans| spans.into_iter().map(|(_, _, v)| v).collect())
}

/// Splice `floor_minus1` ue(v) codes over the span values below it, repacking the RBSP
/// through its trailing stop bit so a non-byte-aligned rewrite stays aligned.
#[cfg(any(target_os = "linux", test))]
fn raise_dpb_spans(nal: &[u8], rbsp: &[u8], spans: &[(usize, usize, u32)], floor_minus1: u32) -> Vec<u8> {
    if spans.iter().all(|&(_, _, v)| v >= floor_minus1) {
        return nal.to_vec();
    }
    let mut bits: Vec<bool> = (0..rbsp.len() * 8).map(|i| rbsp[i / 8] >> (7 - i % 8) & 1 == 1).collect();
    // Discard the old byte padding: keep only through the trailing stop bit, so a splice
    // that is not a whole byte still re-aligns the RBSP correctly.
    let Some(last) = bits.iter().rposition(|&b| b) else { return nal.to_vec() };
    bits.truncate(last + 1);
    for &(start, len, value) in spans.iter().rev() {
        if value >= floor_minus1 {
            continue;
        }
        let code = format!("{:b}", floor_minus1 + 1);
        let mut ue = vec![false; code.len() - 1];
        ue.extend(code.bytes().map(|b| b == b'1'));
        bits.splice(start..start + len, ue);
    }
    let mut packed = vec![0u8; bits.len().div_ceil(8)];
    for (i, &b) in bits.iter().enumerate() {
        if b {
            packed[i / 8] |= 1 << (7 - i % 8);
        }
    }
    let mut out = nal.get(..2).unwrap_or_default().to_vec();
    out.extend(escape_rbsp(&packed));
    out
}

/// Emulation prevention over an RBSP (the inverse of `unescape_rbsp`).
fn escape_rbsp(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + rbsp.len() / 16);
    let mut zeros = 0u32;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}

/// The SPS NAL unit of `parse_sps_missing_extension_flag`'s case, repaired: the missing zero
/// `sps_extension_present_flag` bit inserted just before the trailing one (the RBSP's highest
/// set bit), so strict parsers accept the stored SPS. Everything before that bit is unchanged.
fn repaired_sps(nal: &[u8], rbsp: &[u8]) -> Vec<u8> {
    let last = last_set_bit(rbsp).unwrap_or(0);
    let mut inserted = insert_zero_bit(rbsp, last);
    inserted.truncate((last + 2).div_ceil(8));
    let mut out = nal.get(..2).unwrap_or_default().to_vec();
    out.extend(escape_rbsp(&inserted));
    out
}

/// The `hvcC` record of a stream of `size` pictures (width, height) whose parameter sets are `vps`,
/// `sps` and `pps` (NAL units with their headers, without start codes or length prefixes). An error
/// says why the stream is not the one that was asked for: `bit_depth` 8 is HEVC Main (profile 1),
/// 10 is Main 10 (profile 2), both 4:2:0 with equal luma and chroma depth; any other depth is refused.
pub fn hevc_config(vps: &[u8], sps: &[u8], pps: &[u8], size: (u32, u32), bit_depth: u8) -> Result<HevcConfig, String> {
    let (profile_idc, profile_name) = match bit_depth {
        8 => (1u8, "Main"),
        10 => (2, "Main 10"),
        other => return Err(format!("{other}-bit HEVC is not written by this backend")),
    };
    for (nal, kind, name) in [(vps, 32u8, "VPS"), (sps, 33, "SPS"), (pps, 34, "PPS")] {
        if nal_type(Codec::Hevc, nal) != Some(kind) || nal.len() <= 2 {
            return Err(format!("the encoder's {name} is not a {name} NAL unit"));
        }
        // the record stores each length in 16 bits
        if u16::try_from(nal.len()).is_err() {
            return Err(format!("the {name} is too long for an hvcC record"));
        }
    }
    let rbsp = unescape_rbsp(sps.get(2..).unwrap_or_default());
    // The SPS stored in the record: the driver's own, repaired when it is the
    // missing-extension-flag case strict parsers (ours and ffmpeg's alike) reject.
    let (parsed, stored_sps) = match Sps::parse(&rbsp) {
        Ok(p) => (p, sps.to_vec()),
        Err(e) => match parse_sps_missing_extension_flag(&rbsp) {
            Some(p) => (p, repaired_sps(sps, &rbsp)),
            None => return Err(format!("unreadable HEVC SPS: {e}")),
        },
    };
    let ptl_bytes = rbsp.get(PTL_START..PTL_START + PTL_LEN).ok_or("the HEVC SPS is truncated before its profile / tier / level")?;
    // bytes 5..11 of the record are the 48 general constraint indicator flags
    let constraints = ptl_bytes.get(5..11).ok_or("the HEVC SPS is truncated before its constraint flags")?;
    let general_constraint_indicator_flags = constraints.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b));
    let temporal_id_nested = rbsp.first().is_some_and(|b| b & 1 != 0);

    let ptl = &parsed.ptl;
    if ptl.profile_space != 0 || ptl.profile_idc != profile_idc {
        return Err(format!("the encoder wrote HEVC profile {} (space {}), not {profile_name}", ptl.profile_idc, ptl.profile_space));
    }
    let depth = u32::from(bit_depth);
    if parsed.chroma_format_idc != 1 || parsed.bit_depth_luma != depth || parsed.bit_depth_chroma != depth {
        return Err(format!(
            "the encoder wrote chroma format {} at {}/{} bits, not {bit_depth}-bit 4:2:0",
            parsed.chroma_format_idc, parsed.bit_depth_luma, parsed.bit_depth_chroma
        ));
    }
    let (_, _, w, h) = parsed.crop_rect();
    if (w, h) != size {
        return Err(format!("the encoder wrote {w}x{h} pictures for a {}x{} export", size.0, size.1));
    }
    Ok(HevcConfig {
        general_profile_space: ptl.profile_space,
        general_tier_flag: ptl.tier,
        general_profile_idc: ptl.profile_idc,
        general_profile_compatibility_flags: ptl.compatibility,
        general_constraint_indicator_flags,
        general_level_idc: ptl.level_idc,
        // 0: not specified, which is a valid value for both
        min_spatial_segmentation_idc: 0,
        parallelism_type: 0,
        chroma_format_idc: u8::try_from(parsed.chroma_format_idc).map_err(|_| "chroma format".to_string())?,
        bit_depth_luma: u8::try_from(parsed.bit_depth_luma).map_err(|_| "bit depth".to_string())?,
        bit_depth_chroma: u8::try_from(parsed.bit_depth_chroma).map_err(|_| "bit depth".to_string())?,
        // 0: unspecified average rate, and the frame rate may not be constant
        avg_frame_rate: 0,
        constant_frame_rate: 0,
        num_temporal_layers: u8::try_from(parsed.max_sub_layers_minus1.saturating_add(1)).map_err(|_| "temporal layers".to_string())?,
        temporal_id_nested,
        length_size: 4,
        arrays: vec![
            HevcNalArray { completeness: true, nal_type: 32, nalus: vec![vps.to_vec()] },
            HevcNalArray { completeness: true, nal_type: 33, nalus: vec![stored_sps] },
            HevcNalArray { completeness: true, nal_type: 34, nalus: vec![pps.to_vec()] },
        ],
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn raised_dpb_sps_parses_with_a_larger_buffer() {
        // A VA-API SPS (both drivers): `sps_max_dec_pic_buffering_minus1` is 0, which
        // radeonsi's VCN decoder page-faults on. The rewrite raises it to 4 (buffer of five)
        // and leaves the rest of the SPS alone.
        let sps: Vec<u8> = vec![
            0x42, 0x01, 0x03, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x7b, 0x00, 0x00, 0xa0, 0x02, 0x80, 0x80,
            0x2d, 0x16, 0x5f, 0xf2, 0x48, 0x52, 0xa2, 0x5c, 0x60, 0x20, 0x20, 0x00, 0x00, 0x03, 0x00, 0x20, 0x00, 0x00, 0x03, 0x03, 0x01,
        ];
        let raised = raise_sps_dpb(&sps);
        let rbsp = filmcraft_bitstream::unescape_rbsp(raised.get(2..).unwrap());
        let parsed = Sps::parse(&rbsp).expect("raised SPS parses");
        assert_eq!(parsed.max_dec_pic_buffering, 5);
        assert_eq!((parsed.width, parsed.height), (1280, 720));
        assert_eq!(raise_sps_dpb(&raised), raised, "raising again changes nothing");
    }

    #[test]
    fn raised_dpb_handles_a_non_byte_aligned_rewrite() {
        // The SPS above with only its second DPB field lowered back to 0: raising it again
        // inserts four bits, not a whole byte, so the trailing bits must be rebuilt through
        // the stop bit for the SPS to stay byte-aligned and parse identically after it.
        let sps: Vec<u8> = vec![
            0x42, 0x01, 0x03, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x7b, 0x00, 0x00, 0xa0, 0x02, 0x80, 0x80,
            0x2d, 0x16, 0x5f, 0xf2, 0x48, 0x52, 0xa2, 0x5c, 0x60, 0x20, 0x20, 0x00, 0x00, 0x03, 0x00, 0x20, 0x00, 0x00, 0x03, 0x03, 0x01,
        ];
        let raised = raise_sps_dpb(&sps);
        let raised_rbsp = filmcraft_bitstream::unescape_rbsp(raised.get(2..).unwrap());
        let spans = sps_dpb_spans(&raised_rbsp).expect("raised SPS spans");
        let (start, len, _) = spans[1];
        let mut bits: Vec<bool> = (0..raised_rbsp.len() * 8).map(|i| raised_rbsp[i / 8] >> (7 - i % 8) & 1 == 1).collect();
        bits.splice(start..start + len, [true]);
        let mut packed = vec![0u8; bits.len().div_ceil(8)];
        for (i, &b) in bits.iter().enumerate() {
            if b {
                packed[i / 8] |= 1 << (7 - i % 8);
            }
        }
        let mut fixture = sps[..2].to_vec();
        fixture.extend(escape_rbsp(&packed));
        let before = Sps::parse(&filmcraft_bitstream::unescape_rbsp(fixture.get(2..).unwrap())).expect("fixture parses");
        // The parser reports the highest sub-layer's value, which is the field lowered here.
        assert_eq!(before.max_dec_pic_buffering, 1, "the second field is lowered in the fixture");
        let again = raise_sps_dpb(&fixture);
        let parsed = Sps::parse(&filmcraft_bitstream::unescape_rbsp(again.get(2..).unwrap())).expect("re-raised SPS parses");
        assert_eq!(parsed.max_dec_pic_buffering, 5);
        assert_eq!((parsed.width, parsed.height), (1280, 720));
        assert_eq!(parsed.st_rps, before.st_rps, "fields after the rewrite are unchanged");
    }

    #[test]
    fn raised_vps_dpb_covers_the_raised_sps() {
        // The stored pair must stay legal: sps_max_dec_pic_buffering_minus1[i] may not
        // exceed vps_max_dec_pic_buffering_minus1[i]. Raising the SPS alone (to 4) under
        // an unchanged VPS that signals 0 would break that bound on every sub-layer.
        let vps = unhex(VPS);
        let sps = unhex(SPS);
        let raised_sps = raise_sps_dpb(&sps);
        let floor = sps_dpb_values(&raised_sps).and_then(|v| v.into_iter().max()).unwrap_or(4).max(4);
        let raised_vps = raise_vps_dpb(&vps, floor);
        let vps_rbsp = filmcraft_bitstream::unescape_rbsp(raised_vps.get(2..).unwrap());
        let vspans = vps_dpb_spans(&vps_rbsp).expect("raised VPS walks");
        let sps_rbsp = filmcraft_bitstream::unescape_rbsp(raised_sps.get(2..).unwrap());
        let sspans = sps_dpb_spans(&sps_rbsp).expect("raised SPS walks");
        assert!(!vspans.is_empty() && !sspans.is_empty());
        for &(_, _, sv) in &sspans {
            assert!(vspans.iter().all(|&(_, _, vv)| sv <= vv), "every raised SPS DPB value within the raised VPS bound");
        }
        assert_eq!(raise_vps_dpb(&raised_vps, floor), raised_vps, "raising again changes nothing");
        // Independent check with the strict parser (not the walker under test): the PTL
        // the rewrite splices around is intact, and the walker's spans are the real ones
        // (it must not merely agree with itself at wrong offsets).
        let before = craft_video::hevc::decode::params::Vps::parse(&filmcraft_bitstream::unescape_rbsp(vps.get(2..).unwrap())).expect("fixture VPS parses");
        let after = craft_video::hevc::decode::params::Vps::parse(&vps_rbsp).expect("raised VPS parses");
        assert_eq!(after.id, before.id);
        assert_eq!(after.max_sub_layers_minus1, before.max_sub_layers_minus1);
        assert_eq!(after.ptl.profile_space, before.ptl.profile_space);
        assert_eq!(after.ptl.profile_idc, before.ptl.profile_idc);
        assert_eq!(after.ptl.level_idc, before.ptl.level_idc);
    }

    /// An independent, test-local walk of the VPS sub-layer DPB fields, written from the
    /// syntax (reserved 16 bits, PTL, ordering flag) rather than reusing the production
    /// walker under test.
    fn independent_vps_dpb(rbsp: &[u8]) -> Option<Vec<u32>> {
        struct R<'a> {
            data: &'a [u8],
            pos: usize,
        }
        impl R<'_> {
            fn bit(&mut self) -> Option<u32> {
                let b = (self.data.get(self.pos / 8)? >> (7 - self.pos % 8)) & 1;
                self.pos += 1;
                Some(u32::from(b))
            }
            fn skip(&mut self, n: usize) -> Option<()> {
                for _ in 0..n {
                    self.bit()?;
                }
                Some(())
            }
            fn ue(&mut self) -> Option<u32> {
                let mut zeros = 0usize;
                while self.bit()? == 0 {
                    zeros += 1;
                    if zeros > 31 {
                        return None;
                    }
                }
                let mut v = 1u32;
                for _ in 0..zeros {
                    v = (v << 1) | self.bit()?;
                }
                Some(v - 1)
            }
        }
        let mut r = R { data: rbsp, pos: 0 };
        r.skip(4 + 2 + 6)?; // vps id, base-layer reserved, max_layers_minus1
        let mut max_sub = 0usize;
        for _ in 0..3 {
            max_sub = (max_sub << 1) | r.bit()? as usize;
        }
        r.bit()?; // vps_temporal_id_nesting_flag
        r.skip(16)?; // vps_reserved_0xffff_16bits
        r.skip(96)?; // general PTL: 2+1+5+32 + 4 + 44 constraint bits + level 8
        let (mut profile_present, mut level_present) = (Vec::new(), Vec::new());
        for _ in 0..max_sub {
            profile_present.push(r.bit()?);
            level_present.push(r.bit()?);
        }
        // reserved_zero_2bits pairs fill up to eight sub-layers (none when max_sub == 0).
        if max_sub > 0 {
            for _ in max_sub..8 {
                r.skip(2)?;
            }
        }
        for i in 0..max_sub {
            if profile_present[i] == 1 {
                r.skip(88)?; // sub-layer profile_tier_level minus the level_idc byte
            }
            if level_present[i] == 1 {
                r.skip(8)?;
            }
        }
        let all = r.bit()? == 1;
        let mut values = Vec::new();
        for _ in (if all { 0 } else { max_sub })..=max_sub {
            values.push(r.ue()?);
            r.ue()?;
            r.ue()?;
        }
        Some(values)
    }

    #[test]
    fn raised_vps_dpb_matches_independent_walk_and_sps() {
        // The raised VPS read back by an independent walker (not the production one),
        // paired with the raised SPS read by the strict parser.
        let sps = raise_sps_dpb(&unhex(SPS));
        let sps_count = Sps::parse(&filmcraft_bitstream::unescape_rbsp(sps.get(2..).unwrap())).unwrap().max_dec_pic_buffering;
        let floor = sps_dpb_values(&sps).and_then(|v| v.into_iter().max()).unwrap_or(4).max(4);
        // The Intel fixture has two sub-layers, so the walk must skip the reserved
        // pairs and each present sub-layer profile (88 bits) to reach the values:
        // the original signals [0, 0], and the raise must cover the SPS floor.
        let ihd = unhex(VPS_IHD);
        assert_eq!(
            independent_vps_dpb(&filmcraft_bitstream::unescape_rbsp(ihd.get(2..).unwrap())),
            Some(vec![0, 0]),
            "independent walk reads the Intel VPS signalled values"
        );
        for fixture in [VPS, VPS_IHD, "40010c01ffff016000000300b000000300000300b72c0c000003000400000300f3a0"] {
            let vps = unhex(fixture);
            let raised = raise_vps_dpb(&vps, floor);
            let values = independent_vps_dpb(&filmcraft_bitstream::unescape_rbsp(raised.get(2..).unwrap())).expect("raised VPS walks independently");
            assert!(
                !values.is_empty() && values.iter().all(|&v| v + 1 >= sps_count),
                "independent walk: every VPS DPB covers the raised SPS ({values:?} vs {sps_count})"
            );
        }
        let replay = unhex("40010c01ffff016000000300b000000300000300b72c0c000003000400000300f3a0");
        assert_eq!(independent_vps_dpb(&filmcraft_bitstream::unescape_rbsp(replay.get(2..).unwrap())), Some(vec![1]), "independent walk reads the signalled 1");
    }

    #[test]
    fn raised_vps_dpb_on_a_low_buffering_vps() {
        // A VPS signalling DPB 1 (ffmpeg trace_headers on this Replay VPS:
        // vps_max_dec_pic_buffering_minus1[0] = 1 at RBSP bit 129). The walker must find
        // that field where the syntax puts it (after the reserved 16 bits and the PTL):
        // at the old misaligned offsets it read garbage and left the value unchanged.
        let vps = unhex("40010c01ffff016000000300b000000300000300b72c0c000003000400000300f3a0");
        let rbsp = filmcraft_bitstream::unescape_rbsp(vps.get(2..).unwrap());
        let values = |rbsp: &[u8]| vps_dpb_spans(rbsp).map(|s| s.into_iter().map(|(_, _, v)| v).collect::<Vec<u32>>());
        assert_eq!(values(&rbsp), Some(vec![1]), "the walker finds the signalled DPB value");
        let raised = raise_vps_dpb(&vps, 4);
        let raised_rbsp = filmcraft_bitstream::unescape_rbsp(raised.get(2..).unwrap());
        assert_eq!(values(&raised_rbsp), Some(vec![4]), "the rewrite raises it to 4 at the same field");
        // Not the production walker judging its own rewrite: the independent walk must
        // agree, and a VPS raised to the raised SPS's floor (read with the strict
        // parser) must cover it, since sps_max_dec_pic_buffering_minus1 may not exceed
        // the VPS value for the same sub-layer.
        assert_eq!(independent_vps_dpb(&raised_rbsp), Some(vec![4]), "the independent walk finds the raised value at the same field");
        let raised_sps = raise_sps_dpb(&unhex(SPS));
        let sps_count = Sps::parse(&filmcraft_bitstream::unescape_rbsp(raised_sps.get(2..).unwrap())).expect("raised SPS parses").max_dec_pic_buffering;
        let floor = sps_dpb_values(&raised_sps).and_then(|v| v.into_iter().max()).unwrap_or(4).max(4);
        let raised_full_rbsp = filmcraft_bitstream::unescape_rbsp(raise_vps_dpb(&vps, floor).get(2..).unwrap());
        let independent = independent_vps_dpb(&raised_full_rbsp).expect("raised VPS walks independently");
        assert_eq!(independent, vec![floor], "the independent walk reads the floor value");
        assert!(independent.iter().all(|&v| v + 1 >= sps_count), "the raised VPS covers the raised SPS: {independent:?} vs {sps_count}");
        let before = craft_video::hevc::decode::params::Vps::parse(&rbsp).expect("fixture parses");
        let after = craft_video::hevc::decode::params::Vps::parse(&raised_rbsp).expect("raised parses");
        assert_eq!(
            (after.id, after.max_sub_layers_minus1, after.ptl.profile_idc, after.ptl.level_idc),
            (before.id, before.max_sub_layers_minus1, before.ptl.profile_idc, before.ptl.level_idc)
        );
    }

    use super::*;

    // The parameter sets NVENC wrote for a 1280x720, 24 fps, B-frame HEVC Main stream (RTX 5060, driver
    // 617.14): the coded size is 1280x736 and a conformance window crops it to 1280x720.
    const VPS: &str = "40010c01ffff01600000030090000003000003005d9940c0000003004000000614";
    const SPS: &str = "42010101600000030090000003000003005da00280802e1f1396654a421191bff0c05a8080808a0000030002000003003010";
    const PPS: &str = "4401c1937c0cc9";

    fn unhex(h: &str) -> Vec<u8> {
        (0..h.len()).step_by(2).filter_map(|i| u8::from_str_radix(h.get(i..i + 2)?, 16).ok()).collect()
    }

    fn record() -> HevcConfig {
        hevc_config(&unhex(VPS), &unhex(SPS), &unhex(PPS), (1280, 720), 8).unwrap()
    }

    #[test]
    fn hevc_levels_are_thirty_times_the_level() {
        assert_eq!(level_code(41), Some(123));
        assert_eq!(level_code(10), Some(30));
        assert_eq!(level_code(21), Some(63));
        assert_eq!(level_code(62), Some(186));
        for bad in [0, 11, 42, 53, 70, 255] {
            assert_eq!(level_code(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_level_is_the_lowest_main_tier_one_that_fits() {
        // size and sample rate alone
        assert_eq!(main_tier_level(1280, 720, (30, 1), 5_000), Some(31));
        assert_eq!(main_tier_level(1920, 1080, (30, 1), 8_000), Some(40));
        // the bitrate moves 1080p30 up a level instead of to the High tier (what NVENC picked by itself)
        assert_eq!(main_tier_level(1920, 1080, (30, 1), 18_000), Some(41));
        assert_eq!(main_tier_level(1920, 1080, (60, 1), 12_000), Some(41));
        assert_eq!(main_tier_level(3840, 2160, (30, 1), 22_500), Some(50));
        assert_eq!(main_tier_level(3840, 2160, (30, 1), 60_000), Some(52));
        assert_eq!(main_tier_level(3840, 2160, (60, 1), 60_000), Some(52));
        assert_eq!(main_tier_level(7680, 4320, (30, 1), 60_000), Some(60));
        // 29.97 rounds the sample rate up
        assert_eq!(main_tier_level(1920, 1080, (30_000, 1_001), 8_000), Some(40));
        // a long thin picture is held by the dimension limit, not the area
        assert_eq!(main_tier_level(8192, 64, (30, 1), 1_000), Some(50));
        // beyond every Main tier level, or nonsense: the encoder chooses
        assert_eq!(main_tier_level(1920, 1080, (30, 1), 300_000), None);
        assert_eq!(main_tier_level(16_384, 16_384, (30, 1), 1_000), None);
        assert_eq!(main_tier_level(1920, 1080, (30, 0), 1_000), None);
        assert_eq!(main_tier_level(u32::MAX, u32::MAX, (u32::MAX, 1), u32::MAX), None);
        // every answer is a level the encoder takes
        assert!(main_tier_level(1920, 1080, (30, 1), 18_000).and_then(level_code).is_some());
    }

    #[test]
    fn the_record_is_the_sps_it_came_from() {
        let c = record();
        let sps = unhex(SPS);
        let rbsp = unescape_rbsp(&sps[2..]);
        // profile / tier / compatibility / constraint flags / level are the SPS's own bytes
        assert_eq!(&c.to_bytes()[1..13], &rbsp[1..13]);
        assert_eq!((c.general_profile_space, c.general_tier_flag, c.general_profile_idc), (0, false, 1));
        assert_eq!(c.general_profile_compatibility_flags, 0x6000_0000, "Main and Main 10");
        // progressive_source_flag and frame_only_constraint_flag
        assert_eq!(c.general_constraint_indicator_flags, 0x9000_0000_0000);
        assert_eq!(c.general_level_idc, 93, "level 3.1");
        assert_eq!((c.chroma_format_idc, c.bit_depth_luma, c.bit_depth_chroma), (1, 8, 8));
        assert_eq!((c.num_temporal_layers, c.temporal_id_nested, c.length_size), (1, true, 4));
        assert_eq!(c.arrays.iter().map(|a| (a.nal_type, a.completeness, a.nalus.len())).collect::<Vec<_>>(), vec![(32, true, 1), (33, true, 1), (34, true, 1)]);
        assert_eq!((c.vps(), c.sps(), c.pps()), (vec![&unhex(VPS)[..]], vec![&sps[..]], vec![&unhex(PPS)[..]]));
        assert_eq!(HevcConfig::parse(&c.to_bytes()).unwrap(), c);
    }

    #[test]
    fn the_picture_size_has_to_match_after_cropping() {
        let (v, s, p) = (unhex(VPS), unhex(SPS), unhex(PPS));
        for wrong in [(1280, 736), (1920, 1080), (1280, 719), (0, 0)] {
            let e = hevc_config(&v, &s, &p, wrong, 8).unwrap_err();
            assert!(e.contains("1280x720"), "{e}");
        }
    }

    #[test]
    fn a_stream_that_is_not_main_8_bit_420_is_refused() {
        // The same SPS with the general profile changed (bits of profile_idc in the first PTL byte),
        // the chroma format or the bit depth changed would be other streams: edit the PTL byte only
        // (it sits before any emulation-prevention byte).
        let (v, s, p) = (unhex(VPS), unhex(SPS), unhex(PPS));
        let mut other_profile = s.clone();
        other_profile[3] = (other_profile[3] & !0x1f) | 2; // Main 10
        assert!(hevc_config(&v, &other_profile, &p, (1280, 720), 8).unwrap_err().contains("not Main"));
        let mut other_space = s.clone();
        other_space[3] |= 0x40;
        assert!(hevc_config(&v, &other_space, &p, (1280, 720), 8).is_err());
    }

    // The parameter sets Intel's media driver (iHD, VA-API) wrote for a 640x360 HEVC Main
    // stream: its SPS omits sps_extension_present_flag, ending with rbsp_trailing_bits where
    // the flag belongs (see hevc_config).
    const VPS_IHD: &str = "40010c03ffff01600000030090000003000003003f0000fe0480";
    const SPS_IHD: &str = "42010301600000030090000003000003003f0000a00502016965ff248da25c602020000003002000000303c2";
    const PPS_IHD: &str = "4401c0718112";

    #[test]
    fn an_intel_sps_without_the_extension_flag_is_accepted() {
        let (v, s, p) = (unhex(VPS_IHD), unhex(SPS_IHD), unhex(PPS_IHD));
        let c = hevc_config(&v, &s, &p, (640, 360), 8).unwrap();
        assert_eq!((c.chroma_format_idc, c.bit_depth_luma, c.general_level_idc), (1, 8, 63));
        // the stored SPS is the repaired one (extension flag inserted); it parses strictly,
        // so feeding it back stores it unchanged
        let repaired = c.sps()[0].to_vec();
        assert_ne!(repaired, s);
        let c2 = hevc_config(&v, &repaired, &p, (640, 360), 8).unwrap();
        assert_eq!(c2.sps(), vec![&repaired[..]]);
        // the size still has to match
        assert!(hevc_config(&v, &s, &p, (1280, 720), 8).is_err());
    }

    #[test]
    fn truncated_and_corrupt_parameter_sets_are_errors_never_panics() {
        let (v, s, p) = (unhex(VPS), unhex(SPS), unhex(PPS));
        // every truncation of the SPS
        for n in 0..s.len() {
            assert!(hevc_config(&v, &s[..n], &p, (1280, 720), 8).is_err(), "SPS cut at {n}");
        }
        // a bit flip anywhere in the SPS: an error or a record, but never a panic
        for byte in 0..s.len() {
            for bit in 0..8 {
                let mut m = s.clone();
                m[byte] ^= 1 << bit;
                let r = std::panic::catch_unwind(|| hevc_config(&v, &m, &p, (1280, 720), 8));
                assert!(r.is_ok(), "panic with bit {bit} of byte {byte} flipped");
            }
        }
        // wrong NAL types, empty and one-byte NAL units
        let cases: [(&[u8], &[u8], &[u8]); 5] = [
            (&[], &[], &[]),
            (&[0x40], &[0x42], &[0x44]),
            (&[0x40, 0x01, 0xAA], &[0x42, 0x01], &[0x44, 0x01, 0xBB]),
            (&[0x42, 0x01, 0xAA], &s, &p),
            (&v, &p, &s),
        ];
        for (v, s, p) in cases {
            assert!(hevc_config(v, s, p, (64, 64), 8).is_err(), "{v:?} {s:?} {p:?}");
        }
        // a parameter set too long for the record's 16-bit lengths
        let mut huge = s.clone();
        huge.resize(70_000, 0x55);
        assert!(hevc_config(&v, &huge, &p, (1280, 720), 8).is_err());
    }

    // The parameter sets NVENC wrote for a 1280x720, 24 fps HEVC Main 10 stream with the PQ signal (VUI: BT.2020
    // primaries, SMPTE ST 2084, BT.2020 NCL matrix, limited range) on the same GPU.
    const VPS10: &str = "40010c01ffff2220000003009000000300000300789940c0000003004000000614";
    const SPS10: &str = "420101222000000300900000030000030078a00280802e1f12d96654a421191bff0c05a8488048a000000300200000030301";
    const PPS10: &str = "4401c1933c0cc9";

    #[test]
    fn a_main_10_stream_is_accepted_as_main_10_and_refused_as_main() {
        let (v, s, p) = (unhex(VPS10), unhex(SPS10), unhex(PPS10));
        let c = hevc_config(&v, &s, &p, (1280, 720), 10).unwrap();
        assert_eq!((c.general_profile_space, c.general_tier_flag, c.general_profile_idc), (0, true, 2), "NVENC picked the High tier for level 4 at 12 Mbps");
        assert_eq!(c.general_profile_compatibility_flags, 0x2000_0000, "Main 10 only");
        assert_eq!(c.general_constraint_indicator_flags, 0x9000_0000_0000);
        assert_eq!(c.general_level_idc, 120, "level 4");
        assert_eq!((c.chroma_format_idc, c.bit_depth_luma, c.bit_depth_chroma), (1, 10, 10));
        assert_eq!(HevcConfig::parse(&c.to_bytes()).unwrap(), c);
        // the same stream where Main (8-bit) was asked for, and the 8-bit stream where Main 10 was asked for
        let e = hevc_config(&v, &s, &p, (1280, 720), 8).unwrap_err();
        assert!(e.contains("not Main") && !e.contains("Main 10"), "{e}");
        let e = hevc_config(&unhex(VPS), &unhex(SPS), &unhex(PPS), (1280, 720), 10).unwrap_err();
        assert!(e.contains("not Main 10"), "{e}");
        // no other depth
        for depth in [0, 7, 9, 12, 16, 255] {
            assert!(hevc_config(&v, &s, &p, (1280, 720), depth).is_err(), "{depth}");
        }
        // a Main 10 profile byte with 8-bit depth (or the reverse) is refused whichever is asked for
        let mut forged = s.clone();
        forged[3] = (forged[3] & !0x1f) | 1; // profile_idc 1 (Main) but a 10-bit SPS
        for depth in [8, 10] {
            assert!(hevc_config(&v, &forged, &p, (1280, 720), depth).is_err(), "{depth}");
        }
    }

    #[test]
    fn truncated_and_flipped_main_10_parameter_sets_never_panic() {
        let (v, s, p) = (unhex(VPS10), unhex(SPS10), unhex(PPS10));
        for n in 0..s.len() {
            assert!(hevc_config(&v, &s[..n], &p, (1280, 720), 10).is_err(), "SPS cut at {n}");
        }
        for byte in 0..s.len() {
            for bit in 0..8 {
                let mut m = s.clone();
                m[byte] ^= 1 << bit;
                assert!(std::panic::catch_unwind(|| hevc_config(&v, &m, &p, (1280, 720), 10)).is_ok(), "panic with bit {bit} of byte {byte} flipped");
            }
        }
    }
}
