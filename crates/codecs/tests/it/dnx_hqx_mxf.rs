//! DNxHR HQX in MXF is read with the quantisation weights of whoever wrote the file. An MXF file
//! names its writer in the identification set: synthetic OP1a files from our MXF writer, one
//! HQX frame each, under different identifications.

use std::io::Cursor;
use std::sync::Arc;

use craft_media::mxf::{FrameInfo, MxfWriter, PackageIds, Pattern, PictureCoding, PictureDesc, Rational, WriterConfig};
use craft_video::dnx::{ChromaFormat, Encoder, EncoderConfig, Frame, Profile};
use filmcraft_codecs::MxfSource;
use filmcraft_codecs::video::DNX_MXF_VERSION_MARK;
use filmcraft_frame::PixelData;
use filmcraft_media::{FrameRequest, MediaSource};
use filmcraft_time::Tick;

const W: u32 = 640;
const H: u32 = 368;

/// A textured luma plane, so the two weight tables give different pictures.
fn source() -> Frame {
    let mut src = Frame::new(W, H, ChromaFormat::Yuv422, 10, false);
    for (i, y) in src.y.iter_mut().enumerate() {
        let (x, line) = (i as u32 % W, i as u32 / W);
        *y = (64 + (x * 7 + line * 13) % 800 + (x.wrapping_mul(73856093) ^ line.wrapping_mul(19349663)) % 60) as u16;
    }
    src
}

/// The luma our importer decodes from an HQX frame (written with Table D.1) in an MXF file that
/// names `company`, `product` and `version`.
fn luma(company: &str, product: &str, version: &str) -> Vec<u16> {
    let mut encoder = EncoderConfig::new(Profile::Hqx, W, H);
    encoder.bit_depth = 10;
    let data = Encoder::with_config(encoder).unwrap().encode(&source()).unwrap();
    let mut cfg = WriterConfig::new(Pattern::Op1a, Rational::new(25, 1), PackageIds::from_seed("hqx test", "A001"));
    cfg.picture = Some(PictureDesc::new(PictureCoding::Vc3 { cid: Profile::Hqx.cid() }, W, H));
    (cfg.company, cfg.product, cfg.version) = (company.into(), product.into(), version.into());
    let mut writer = MxfWriter::new(Cursor::new(Vec::new()), cfg).unwrap();
    writer.push_picture(&data, FrameInfo::intra()).unwrap();
    let bytes: Arc<[u8]> = writer.finish().unwrap().into_inner().into();
    let frame = MxfSource::open("hqx.mxf", bytes).unwrap().video_frame(FrameRequest::full(Tick::ZERO)).unwrap();
    match &frame.data {
        PixelData::Yuv16 { planes, .. } => planes[0].to_vec(),
        _ => panic!("a 10-bit frame"),
    }
}

#[test]
fn dnxhr_hqx_in_mxf_is_read_with_its_writer_s_weights() {
    let src = source().y;
    let error = |decoded: &[u16]| decoded.iter().zip(&src).map(|(&a, &b)| (a as f64 - b as f64).powi(2)).sum::<f64>();
    let standard = luma("Acme", "Editor", "9.9");
    // the frame was written with Table D.1, so that reading is the nearer one
    let old_export = luma("FilmCraft", "FilmCraft", "0.21.0");
    assert!(error(&standard) * 1.2 < error(&old_export), "{} as written, {} with Table D.4", error(&standard), error(&old_export));
    for (company, product, version) in [("FFmpeg", "OP1a Muxer", "62.3.100"), ("FFmpeg", "OP1a Muxer", "63.1.102"), ("FFmpeg", "OP1a Muxer", "63.9.100")] {
        assert_eq!(luma(company, product, version), old_export, "{company} {product} {version}");
    }
    let marked = format!("0.21.0{DNX_MXF_VERSION_MARK}");
    for (company, product, version) in
        [("FilmCraft", "FilmCraft", marked.as_str()), ("FFmpeg", "OP1a Muxer", "63.1.103"), ("FFmpeg", "OP1a Muxer", "63.16.100"), ("Acme", "Editor", "0.21.0")]
    {
        assert_eq!(luma(company, product, version), standard, "{company} {product} {version}");
    }
}
