//! AV1 OBU bitstream parsing, ISOBMFF sample packing, `av1C` construction, and
//! IVF framing — pure Rust, no external dependencies.

use std::io::{self, Read};

pub const OBU_SEQUENCE_HEADER: u8 = 1;
pub const OBU_TEMPORAL_DELIMITER: u8 = 2;
pub const OBU_FRAME_HEADER: u8 = 3;
pub const OBU_TILE_GROUP: u8 = 4;
pub const OBU_METADATA: u8 = 5;
pub const OBU_FRAME: u8 = 6;
pub const OBU_REDUNDANT_FRAME_HEADER: u8 = 7;
pub const OBU_TILE_LIST: u8 = 8;
pub const OBU_PADDING: u8 = 15;

/// Parsed `AV1CodecConfigurationRecord` (`av1C` box payload, AV1-ISOBMFF §2.3.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Av1Config {
    record: Vec<u8>,
}

impl Av1Config {
    /// Raw bytes for the `av1C` box body (4-byte header + `configOBUs`).
    pub fn record(&self) -> &[u8] {
        &self.record
    }

    /// Consume into raw `av1C` bytes.
    pub fn into_record(self) -> Vec<u8> {
        self.record
    }

    /// Wrap an existing `av1C` box body.
    pub fn from_record(record: Vec<u8>) -> Option<Self> {
        (record.len() >= 4 && (record[0] & 0x80) != 0).then_some(Self { record })
    }
}

/// One AV1 temporal unit packed for an MP4 sample (`AV1-ISOBMFF §2.4`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Av1Sample {
    /// ISOBMFF sample payload: normalized OBUs with `obu_has_size_field = 1`,
    /// temporal delimiters / padding / tile-lists / redundant frame headers removed.
    pub data: Vec<u8>,
    /// Extracted `av1C` configuration when an `OBU_SEQUENCE_HEADER` was present.
    pub config: Option<Av1Config>,
    /// Whether this sample is a random-access keyframe (`KEY_FRAME` with `show_existing_frame == 0`).
    pub key: bool,
}

#[derive(Clone, Copy, Debug)]
struct Obu<'a> {
    header: u8,
    obu_type: u8,
    ext: Option<u8>,
    payload: &'a [u8],
}

impl<'a> Obu<'a> {
    /// Serialize as a canonical OBU with `obu_has_size_field = 1` and minimal LEB128 length.
    fn write_to(&self, out: &mut Vec<u8>) {
        out.push(self.header | 0x02);
        if let Some(ext) = self.ext {
            out.push(ext);
        }
        write_leb128(self.payload.len() as u64, out);
        out.extend_from_slice(self.payload);
    }
}

#[derive(Clone, Copy, Debug)]
struct SequenceInfo {
    seq_profile: u8,
    seq_level_idx_0: u8,
    seq_tier_0: u8,
    reduced_still_picture: bool,
    high_bitdepth: bool,
    twelve_bit: bool,
    monochrome: bool,
    subsampling_x: bool,
    subsampling_y: bool,
    chroma_sample_position: u8,
    matrix_coefficients: Option<u8>,
}

/// Pack a raw AV1 temporal unit (from an encoder, IVF frame, or MFT output) into
/// an ISOBMFF sample:
/// - Normalizes any trailing size-less OBU so every OBU carries `obu_has_size_field = 1`.
/// - Strips `OBU_TEMPORAL_DELIMITER`, `OBU_REDUNDANT_FRAME_HEADER`, `OBU_TILE_LIST`, `OBU_PADDING`.
/// - Keeps `OBU_SEQUENCE_HEADER` in-band and builds [`Av1Config`] when present.
/// - Detects keyframes from `OBU_FRAME` / `OBU_FRAME_HEADER`.
pub fn pack_sample(raw: &[u8]) -> Av1Sample {
    let mut data = Vec::with_capacity(raw.len());
    let mut config = None;
    let mut reduced_still = false;
    let mut key = false;

    for obu in iter_obus(raw) {
        match obu.obu_type {
            OBU_TEMPORAL_DELIMITER | OBU_REDUNDANT_FRAME_HEADER | OBU_TILE_LIST | OBU_PADDING => {}
            OBU_SEQUENCE_HEADER => {
                let norm_start = data.len();
                obu.write_to(&mut data);
                let norm_obu = &data[norm_start..];
                if let Some(seq) = parse_sequence_header(obu.payload) {
                    reduced_still = seq.reduced_still_picture;
                    if seq.reduced_still_picture {
                        key = true;
                    }
                    let mut record = Vec::with_capacity(4 + norm_obu.len());
                    record.push(0x81); // marker = 1, version = 1
                    record.push(((seq.seq_profile & 0x07) << 5) | (seq.seq_level_idx_0 & 0x1F));
                    record.push(
                        ((seq.seq_tier_0 & 0x01) << 7)
                            | ((seq.high_bitdepth as u8) << 6)
                            | ((seq.twelve_bit as u8) << 5)
                            | ((seq.monochrome as u8) << 4)
                            | ((seq.subsampling_x as u8) << 3)
                            | ((seq.subsampling_y as u8) << 2)
                            | (seq.chroma_sample_position & 0x03),
                    );
                    record.push(0x00);
                    record.extend_from_slice(norm_obu);
                    config = Some(Av1Config { record });
                }
            }
            OBU_FRAME | OBU_FRAME_HEADER => {
                obu.write_to(&mut data);
                if reduced_still {
                    key = true;
                } else if let Some(&b0) = obu.payload.first() {
                    let show_existing_frame = (b0 >> 7) & 1;
                    let frame_type = (b0 >> 5) & 0x03;
                    if show_existing_frame == 0 && frame_type == 0 {
                        key = true;
                    }
                }
            }
            _ => {
                obu.write_to(&mut data);
            }
        }
    }

    Av1Sample { data, config, key }
}

/// Whether an ISOBMFF AV1 sample (or OBU stream) contains an `OBU_SEQUENCE_HEADER`.
pub fn has_sequence_header(sample: &[u8]) -> bool {
    iter_obus(sample).any(|o| o.obu_type == OBU_SEQUENCE_HEADER)
}

/// Slice the `configOBUs` bytes after the 4-byte `av1C` header.
pub fn av1c_config_obus(av1c: &[u8]) -> &[u8] {
    if av1c.len() > 4 { &av1c[4..] } else { &[] }
}

/// Ensure an AV1 keyframe sample carries an in-band `OBU_SEQUENCE_HEADER` by
/// prepending `av1C`'s `configOBUs` when missing.
pub fn with_sequence_header(sample: Vec<u8>, av1c: &[u8]) -> Vec<u8> {
    if has_sequence_header(&sample) {
        return sample;
    }
    let seq = av1c_config_obus(av1c);
    if seq.is_empty() {
        return sample;
    }
    let mut out = Vec::with_capacity(seq.len() + sample.len());
    out.extend_from_slice(seq);
    out.extend_from_slice(&sample);
    out
}

/// Extract the H.273 matrix coefficients from an `av1C` box's sequence header,
/// if its `color_config` explicitly specifies one.
pub fn av1c_matrix(av1c: &[u8]) -> Option<u8> {
    let seq_obu = iter_obus(av1c_config_obus(av1c)).find(|o| o.obu_type == OBU_SEQUENCE_HEADER)?;
    parse_sequence_header(seq_obu.payload)?.matrix_coefficients
}

/// Read and validate the 32-byte `DKIF` IVF stream header.
pub fn read_ivf_header(r: &mut impl Read) -> io::Result<()> {
    let mut hdr = [0u8; 32];
    r.read_exact(&mut hdr)?;
    if &hdr[0..4] != b"DKIF" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not an IVF stream"));
    }
    let hdr_len = u16::from_le_bytes([hdr[6], hdr[7]]) as usize;
    if hdr_len > 32 {
        let mut skip = vec![0u8; hdr_len - 32];
        r.read_exact(&mut skip)?;
    }
    Ok(())
}

/// Read the next IVF frame into `buf`, returning its 64-bit PTS or `Ok(None)` on clean EOF.
pub fn read_ivf_frame(r: &mut impl Read, buf: &mut Vec<u8>) -> io::Result<Option<u64>> {
    let mut hdr = [0u8; 12];
    let mut read = 0usize;
    while read < hdr.len() {
        match r.read(&mut hdr[read..]) {
            Ok(0) => {
                if read == 0 {
                    return Ok(None);
                }
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated IVF frame header"));
            }
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let size = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
    let pts = u64::from_le_bytes(hdr[4..12].try_into().unwrap());
    // A frame's at most a few MB: a size past that is a stream out of step,
    // not 4 GB to allocate.
    if size > 256 << 20 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("an IVF frame of {size} bytes")));
    }
    buf.resize(size, 0);
    r.read_exact(buf)?;
    Ok(Some(pts))
}

fn iter_obus(mut data: &[u8]) -> impl Iterator<Item = Obu<'_>> {
    std::iter::from_fn(move || {
        let &header = data.first()?;
        // obu_forbidden_bit (MSB) must be 0.
        if (header & 0x80) != 0 {
            data = &[];
            return None;
        }
        let obu_type = (header >> 3) & 0x0F;
        let has_ext = (header & 0x04) != 0;
        let has_size = (header & 0x02) != 0;
        let mut at = 1usize;

        let ext = if has_ext {
            let Some(&b) = data.get(at) else {
                data = &[];
                return None;
            };
            at += 1;
            Some(b)
        } else {
            None
        };

        let (payload, consumed) = if has_size {
            let Some((len, nbytes)) = read_leb128(&data[at..]) else {
                data = &[];
                return None;
            };
            at += nbytes;
            let end = at.checked_add(len as usize)?;
            let Some(payload) = data.get(at..end) else {
                data = &[];
                return None;
            };
            (payload, end)
        } else {
            (&data[at..], data.len())
        };

        data = &data[consumed..];
        Some(Obu { header, obu_type, ext, payload })
    })
}

fn read_leb128(data: &[u8]) -> Option<(u64, usize)> {
    let mut val = 0u64;
    for i in 0..8 {
        let &b = data.get(i)?;
        val |= ((b & 0x7F) as u64) << (i * 7);
        if (b & 0x80) == 0 {
            return (val <= u32::MAX as u64).then_some((val, i + 1));
        }
    }
    None
}

fn write_leb128(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

fn parse_sequence_header(payload: &[u8]) -> Option<SequenceInfo> {
    let mut r = BitReader::new(payload);
    let seq_profile = r.bits(3)? as u8;
    let _still_picture = r.bits(1)?;
    let reduced = r.bits(1)? == 1;

    let mut seq_level_idx_0 = 0u8;
    let mut seq_tier_0 = 0u8;

    if reduced {
        seq_level_idx_0 = r.bits(5)? as u8;
    } else {
        let timing_info_present = r.bits(1)? == 1;
        let mut decoder_model_info_present = false;
        let mut buffer_delay_length_minus_1 = 0u8;
        if timing_info_present {
            r.skip(32)?; // num_units_in_display_tick
            r.skip(32)?; // time_scale
            let equal_picture_interval = r.bits(1)? == 1;
            if equal_picture_interval {
                r.uvlc()?; // num_ticks_per_picture_minus_1
            }
            decoder_model_info_present = r.bits(1)? == 1;
            if decoder_model_info_present {
                buffer_delay_length_minus_1 = r.bits(5)? as u8;
                r.skip(32)?; // num_units_in_decoding_tick
                r.skip(5)?; // buffer_removal_time_length_minus_1
                r.skip(5)?; // frame_presentation_time_length_minus_1
            }
        }
        let initial_display_delay_present = r.bits(1)? == 1;
        let ops_cnt = r.bits(5)? + 1;
        for i in 0..ops_cnt {
            r.skip(12)?; // operating_point_idc[i]
            let level = r.bits(5)? as u8;
            let tier = if level > 7 { r.bits(1)? as u8 } else { 0 };
            if i == 0 {
                seq_level_idx_0 = level;
                seq_tier_0 = tier;
            }
            if decoder_model_info_present && r.bits(1)? == 1 {
                let n = buffer_delay_length_minus_1 as usize + 1;
                r.skip(n * 2 + 1)?;
            }
            if initial_display_delay_present && r.bits(1)? == 1 {
                r.skip(4)?;
            }
        }
    }

    let w_bits = r.bits(4)? as usize + 1;
    let h_bits = r.bits(4)? as usize + 1;
    r.skip(w_bits)?; // max_frame_width_minus_1
    r.skip(h_bits)?; // max_frame_height_minus_1

    if !reduced && r.bits(1)? == 1 {
        // frame_id_numbers_present_flag
        r.skip(4 + 3)?;
    }

    r.skip(3)?; // use_128x128_superblock, enable_filter_intra, enable_intra_edge_filter

    if !reduced {
        r.skip(4)?; // interintra_compound, masked_compound, warped_motion, dual_filter
        let enable_order_hint = r.bits(1)? == 1;
        if enable_order_hint {
            r.skip(2)?; // enable_jnt_comp, enable_ref_frame_mvs
        }
        let seq_choose_screen = r.bits(1)? == 1;
        let seq_force_screen = if seq_choose_screen { 2 } else { r.bits(1)? };
        if seq_force_screen > 0 {
            let seq_choose_int_mv = r.bits(1)? == 1;
            if !seq_choose_int_mv {
                r.skip(1)?; // seq_force_integer_mv
            }
        }
        if enable_order_hint {
            r.skip(3)?; // order_hint_bits_minus_1
        }
    }

    r.skip(3)?; // enable_superres, enable_cdef, enable_restoration

    // color_config() (AV1 Spec §5.5.2)
    let high_bitdepth = r.bits(1)? == 1;
    let twelve_bit = if seq_profile == 2 && high_bitdepth {
        r.bits(1)? == 1
    } else {
        false
    };
    let monochrome = if seq_profile == 1 {
        false
    } else {
        r.bits(1)? == 1
    };
    let color_description_present = r.bits(1)? == 1;
    let (color_primaries, transfer_characteristics, matrix_coefficients_val) = if color_description_present {
        (r.bits(8)? as u8, r.bits(8)? as u8, r.bits(8)? as u8)
    } else {
        (2, 2, 2)
    };
    let matrix_coefficients = color_description_present.then_some(matrix_coefficients_val);

    let (subsampling_x, subsampling_y, chroma_sample_position) = if monochrome {
        r.skip(1)?; // color_range
        (true, true, 0)
    } else if color_primaries == 1 && transfer_characteristics == 13 && matrix_coefficients_val == 0 {
        (false, false, 0)
    } else {
        r.skip(1)?; // color_range
        let (sx, sy) = match seq_profile {
            0 => (true, true),
            1 => (false, false),
            _ => {
                if twelve_bit {
                    let sx = r.bits(1)? == 1;
                    let sy = if sx { r.bits(1)? == 1 } else { false };
                    (sx, sy)
                } else {
                    (true, false)
                }
            }
        };
        let csp = if sx && sy { r.bits(2)? as u8 } else { 0 };
        (sx, sy, csp)
    };

    Some(SequenceInfo {
        seq_profile,
        seq_level_idx_0,
        seq_tier_0,
        reduced_still_picture: reduced,
        high_bitdepth,
        twelve_bit,
        monochrome,
        subsampling_x,
        subsampling_y,
        chroma_sample_position,
        matrix_coefficients,
    })
}

/// Most-significant-bit-first reader for AV1 sequence headers.
struct BitReader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn bits(&mut self, n: usize) -> Option<u32> {
        let mut out = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.at >> 3)?;
            let bit = (byte >> (7 - (self.at & 7))) & 1;
            out = (out << 1) | bit as u32;
            self.at += 1;
        }
        Some(out)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        let end = self.at.checked_add(n)?;
        if end > self.data.len() * 8 {
            return None;
        }
        self.at = end;
        Some(())
    }

    fn uvlc(&mut self) -> Option<u32> {
        let mut leading_zeros = 0usize;
        while self.bits(1)? == 0 {
            leading_zeros += 1;
            if leading_zeros >= 32 {
                return Some(u32::MAX);
            }
        }
        if leading_zeros == 0 {
            return Some(0);
        }
        let v = self.bits(leading_zeros)?;
        Some(v + (1u32 << leading_zeros) - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct BitWriter {
        bits: Vec<u8>,
    }

    impl BitWriter {
        fn new() -> Self {
            Self { bits: Vec::new() }
        }

        fn push(&mut self, val: u32, n: usize) {
            for i in (0..n).rev() {
                self.bits.push(((val >> i) & 1) as u8);
            }
        }

        fn finish(self) -> Vec<u8> {
            let mut out = Vec::new();
            for chunk in self.bits.chunks(8) {
                let mut byte = 0u8;
                for (i, &b) in chunk.iter().enumerate() {
                    byte |= b << (7 - i);
                }
                out.push(byte);
            }
            out
        }
    }

    fn make_obu(obu_type: u8, payload: &[u8], with_size: bool) -> Vec<u8> {
        let mut out = vec![(obu_type << 3) | if with_size { 0x02 } else { 0x00 }];
        if with_size {
            write_leb128(payload.len() as u64, &mut out);
        }
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn pack_sample_strips_td_extracts_av1c_and_detects_keyframe() {
        // 1080p Main profile, level 4.0, 8-bit 4:2:0 BT.709 sequence header payload.
        let mut w = BitWriter::new();
        w.push(0, 3); // seq_profile = 0 (Main)
        w.push(0, 1); // still_picture
        w.push(0, 1); // reduced_still_picture_header
        w.push(0, 1); // timing_info_present
        w.push(0, 1); // initial_display_delay_present
        w.push(0, 5); // operating_points_cnt_minus_1 = 0
        w.push(0, 12); // operating_point_idc
        w.push(8, 5); // seq_level_idx = 8 (level 4.0)
        w.push(0, 1); // seq_tier = 0
        w.push(10, 4); // frame_width_bits_minus_1 (11 bits)
        w.push(10, 4); // frame_height_bits_minus_1 (11 bits)
        w.push(1919, 11);
        w.push(1079, 11);
        w.push(0, 1); // frame_id_numbers_present
        w.push(1, 3); // superblock, filter_intra, intra_edge
        w.push(0, 5); // interintra, masked, warped, dual, order_hint
        w.push(1, 1); // seq_choose_screen_content_tools
        w.push(1, 1); // seq_choose_integer_mv
        w.push(0, 3); // superres, cdef, restoration
        // color_config: 8-bit, 4:2:0, BT.709 (1/1/1)
        w.push(0, 1); // high_bitdepth = 0
        w.push(0, 1); // mono_chrome = 0
        w.push(1, 1); // color_description_present = 1
        w.push(1, 8); // primaries = 1
        w.push(1, 8); // transfer = 1
        w.push(1, 8); // matrix = 1 (BT.709)
        w.push(0, 1); // color_range = studio
        w.push(0, 2); // chroma_sample_position = 0
        w.push(0, 1); // separate_uv_delta_q
        w.push(0, 1); // film_grain_params_present
        let seq_payload = w.finish();

        // Construct temporal delimiter + sequence header + keyframe OBU_FRAME.
        let mut raw = vec![0x12, 0x00]; // OBU_TEMPORAL_DELIMITER
        raw.extend(make_obu(OBU_SEQUENCE_HEADER, &seq_payload, true));
        raw.extend(make_obu(OBU_FRAME, &[0x00, 0xAA, 0xBB], true)); // show_existing_frame=0, frame_type=0 (KEY)
        raw.extend(make_obu(OBU_PADDING, &[0x00, 0x00], true));

        let key_sample = pack_sample(&raw);
        assert!(key_sample.key);
        assert!(has_sequence_header(&key_sample.data));
        // TD (0x12, 0x00) and PADDING stripped, sequence header kept in-band.
        assert!(!key_sample.data.starts_with(&[0x12, 0x00]));
        let cfg = key_sample.config.expect("keyframe extracted av1C");
        assert_eq!(&cfg.record()[..4], &[0x81, 0x08, 0x0C, 0x00]);
        assert_eq!(av1c_matrix(cfg.record()), Some(1));

        // Inter frame: temporal delimiter + OBU_FRAME with frame_type = 1 (INTER, bits 6..5 = 01 -> 0x20).
        let mut inter_raw = vec![0x12, 0x00];
        inter_raw.extend(make_obu(OBU_FRAME, &[0x20, 0x11, 0x22], true));
        let inter_sample = pack_sample(&inter_raw);
        assert!(!inter_sample.key);
        assert!(inter_sample.config.is_none());
        assert!(!has_sequence_header(&inter_sample.data));
        assert_eq!(inter_sample.data, make_obu(OBU_FRAME, &[0x20, 0x11, 0x22], true));
    }

    #[test]
    fn sequence_header_edge_cases_timing_10bit_bt601_and_sizeless_obu() {
        let mut w = BitWriter::new();
        w.push(2, 3); // seq_profile = 2 (Professional)
        w.push(0, 1); // still_picture
        w.push(0, 1); // reduced = 0
        w.push(1, 1); // timing_info_present = 1
        w.push(1, 32); // num_units_in_display_tick
        w.push(60, 32); // time_scale
        w.push(1, 1); // equal_picture_interval = 1
        w.push(0b1, 1); // uvlc(0) = 1 bit '1'
        w.push(1, 1); // decoder_model_info_present = 1
        w.push(9, 5); // buffer_delay_length_minus_1 = 9 (10 bits)
        w.push(1, 32);
        w.push(4, 5);
        w.push(4, 5);
        w.push(1, 1); // initial_display_delay_present = 1
        w.push(1, 5); // operating_points_cnt_minus_1 = 1 (2 ops)
        // op 0
        w.push(0, 12);
        w.push(13, 5); // level 13 > 7 -> tier present
        w.push(1, 1); // seq_tier_0 = 1
        w.push(1, 1); // decoder_model_present_for_this_op[0] = 1
        w.push(0, 10 + 10 + 1); // buffer delays + low_delay_mode
        w.push(1, 1); // initial_display_delay_present_for_this_op[0] = 1
        w.push(3, 4);
        // op 1
        w.push(0, 12);
        w.push(4, 5); // level 4 <= 7 -> no tier
        w.push(0, 1);
        w.push(0, 1);
        // dimensions
        w.push(11, 4);
        w.push(10, 4);
        w.push(3839, 12);
        w.push(2159, 11);
        w.push(1, 1); // frame_id_numbers_present = 1
        w.push(3, 4);
        w.push(2, 3);
        w.push(0, 3); // sb, filter_intra, intra_edge
        w.push(0, 4); // interintra..dual
        w.push(1, 1); // enable_order_hint = 1
        w.push(0, 2); // jnt, ref_mvs
        w.push(0, 1); // seq_choose_screen = 0
        w.push(1, 1); // seq_force_screen = 1
        w.push(0, 1); // seq_choose_int_mv = 0
        w.push(1, 1); // seq_force_int_mv
        w.push(6, 3); // order_hint_bits_minus_1
        w.push(0, 3); // superres, cdef, restoration
        // color_config: 10-bit 4:2:2 BT.601
        w.push(1, 1); // high_bitdepth = 1
        w.push(0, 1); // twelve_bit = 0 (so 10-bit)
        w.push(0, 1); // mono_chrome = 0
        w.push(1, 1); // color_description_present = 1
        w.push(6, 8); // primaries
        w.push(6, 8); // transfer
        w.push(6, 8); // matrix = 6 (BT.601)
        w.push(0, 1); // color_range
        let seq_payload = w.finish();

        // Encode without size field on the trailing OBU_FRAME and multi-byte LEB128 (> 127 bytes payload).
        let mut raw = make_obu(OBU_SEQUENCE_HEADER, &seq_payload, true);
        let big_frame = vec![0x00; 200];
        raw.extend(make_obu(OBU_FRAME, &big_frame, false)); // no size field

        let packed = pack_sample(&raw);
        assert!(packed.key);
        let cfg = packed.config.unwrap();
        // profile 2 ((2<<5)=0x40) | level 13 (0x0D) = 0x4D
        // tier 1 (0x80) | high_bitdepth 1 (0x40) | twelve_bit 0 | mono 0 | sx 1 (0x08) | sy 0 | csp 0 = 0xC8
        assert_eq!(&cfg.record()[..4], &[0x81, 0x4D, 0xC8, 0x00]);
        assert_eq!(av1c_matrix(cfg.record()), Some(6));
        // Normalized trailing OBU must now have obu_has_size_field = 1 and 2-byte LEB128 for 200 (0xC8 0x01).
        let big_expected = make_obu(OBU_FRAME, &big_frame, true);
        assert!(packed.data.ends_with(&big_expected));
    }

    #[test]
    fn ivf_roundtrip() {
        let mut ivf = Vec::new();
        ivf.extend_from_slice(b"DKIF");
        ivf.extend_from_slice(&0u16.to_le_bytes());
        ivf.extend_from_slice(&32u16.to_le_bytes());
        ivf.extend_from_slice(b"AV01");
        ivf.extend_from_slice(&1280u16.to_le_bytes());
        ivf.extend_from_slice(&720u16.to_le_bytes());
        ivf.extend_from_slice(&60u32.to_le_bytes());
        ivf.extend_from_slice(&1u32.to_le_bytes());
        ivf.extend_from_slice(&2u32.to_le_bytes());
        ivf.extend_from_slice(&0u32.to_le_bytes());

        let f1 = [1u8, 2, 3, 4];
        let f2 = [5u8, 6, 7];
        ivf.extend_from_slice(&(f1.len() as u32).to_le_bytes());
        ivf.extend_from_slice(&0u64.to_le_bytes());
        ivf.extend_from_slice(&f1);
        ivf.extend_from_slice(&(f2.len() as u32).to_le_bytes());
        ivf.extend_from_slice(&1u64.to_le_bytes());
        ivf.extend_from_slice(&f2);

        let mut cur = Cursor::new(ivf);
        read_ivf_header(&mut cur).unwrap();
        let mut buf = Vec::new();
        assert_eq!(read_ivf_frame(&mut cur, &mut buf).unwrap(), Some(0));
        assert_eq!(buf, f1);
        assert_eq!(read_ivf_frame(&mut cur, &mut buf).unwrap(), Some(1));
        assert_eq!(buf, f2);
        assert_eq!(read_ivf_frame(&mut cur, &mut buf).unwrap(), None);
    }

    #[test]
    fn reduced_still_and_profile1_srgb_and_config_obus() {
        let mut w = BitWriter::new();
        w.push(1, 3); // seq_profile = 1 (High 4:4:4)
        w.push(1, 1); // still_picture = 1
        w.push(1, 1); // reduced_still_picture_header = 1
        w.push(4, 5); // seq_level_idx = 4
        w.push(6, 4); // w_bits - 1 = 6 (7 bits)
        w.push(6, 4); // h_bits - 1 = 6 (7 bits)
        w.push(63, 7); // 64
        w.push(63, 7); // 64
        w.push(0, 3); // superblock, filter_intra, intra_edge
        w.push(0, 3); // superres, cdef, restoration
        w.push(0, 1); // high_bitdepth = 0
        // profile 1 skips mono_chrome
        w.push(1, 1); // color_description_present = 1
        w.push(1, 8); // primaries = 1 (BT.709)
        w.push(13, 8); // transfer = 13 (sRGB)
        w.push(0, 8); // matrix = 0 (Identity)
        // sRGB identity skips color_range & chroma_sample_position
        w.push(0, 1); // separate_uv_delta_q
        w.push(0, 1); // film_grain_params_present
        let seq_payload = w.finish();

        let seq_obu = make_obu(OBU_SEQUENCE_HEADER, &seq_payload, true);
        let mut raw = seq_obu.clone();
        // Reduced still frame header has non-zero first byte, yet reduced_still_picture_header makes it a keyframe.
        raw.extend(make_obu(OBU_FRAME, &[0xFF, 0x01], true));
        let packed = pack_sample(&raw);
        assert!(packed.key);
        let cfg = packed.config.unwrap();
        // profile 1 (0x20) | level 4 (0x04) = 0x24; subsampling_x=0, subsampling_y=0 -> byte2 = 0x00
        assert_eq!(&cfg.record()[..4], &[0x81, 0x24, 0x00, 0x00]);
        assert_eq!(av1c_config_obus(cfg.record()), seq_obu.as_slice());
        assert_eq!(av1c_matrix(cfg.record()), Some(0));

        // Keyframe missing an in-band sequence header gets configOBUs prepended once.
        let bare_frame = make_obu(OBU_FRAME, &[0x00, 0x42], true);
        assert!(!has_sequence_header(&bare_frame));
        let fixed = with_sequence_header(bare_frame.clone(), cfg.record());
        assert!(has_sequence_header(&fixed));
        assert!(fixed.starts_with(&seq_obu));
        assert!(fixed.ends_with(&bare_frame));
        assert_eq!(with_sequence_header(fixed.clone(), cfg.record()), fixed);
    }
}
