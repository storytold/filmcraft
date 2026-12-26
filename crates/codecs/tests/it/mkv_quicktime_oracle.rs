//! DNxHR taken from a MOV into Matroska by ffmpeg, which stores it as `V_QUICKTIME`: the track plays as the MOV
//! does.

use crate::common;

use common::*;
use filmcraft_media::FrameRequest;
use filmcraft_time::Tick;

#[test]
fn dnxhr_in_matroska_is_the_same_video_as_in_a_mov() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let made = ["-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=25:duration=0.12", "-c:v", "dnxhd", "-profile:v", "dnxhr_sq", "-pix_fmt", "yuv422p"];
    let Some(mov) = fixture(&ff, "quicktime_dnxhr_720p.mov", &made) else {
        eprintln!("SKIPPED: this ffmpeg can't encode DNxHR");
        return;
    };
    let mkv = fixture(&ff, "quicktime_dnxhr_720p.mkv", &["-i", mov.to_str().unwrap(), "-c", "copy"]).expect("ffmpeg copies it into Matroska");
    let (mov, mkv) = (filmcraft_codecs::open_bytes("a.mov", bytes(&mov)).unwrap(), filmcraft_codecs::open_bytes("a.mkv", bytes(&mkv)).unwrap());
    let (a, b) = (mov.info().video.clone().unwrap(), mkv.info().video.clone().unwrap());
    assert_eq!((a.codec, a.pixel_format, a.width, a.height, a.color), (b.codec, b.pixel_format, b.width, b.height, b.color));
    for k in 0..3 {
        let at = FrameRequest::full(Tick::from_rational(k, 1, 25));
        assert_eq!(planes(&mov.video_frame(at).unwrap()), planes(&mkv.video_frame(at).unwrap()), "frame {k}");
    }
}
