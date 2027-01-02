//! The cut check on a made film ([`filmcraft_testkit::film`]).

use filmcraft_testkit::film::{Film, Take};
use filmcraft_time::Tick;

use super::{Neighbour, two_pictures};
use crate::image::Image;

/// Picture `n` of `take` at 30 pictures a second.
fn picture(take: Take, n: i64) -> Option<Image> {
    if n < 0 {
        return None;
    }
    let film = Film::new(960, 540, take);
    let mut img = Image::new(film.width, film.height);
    let mut row = vec![0u8; film.width * 4];
    for (y, out) in img.px.chunks_mut(film.width * 4).enumerate() {
        // no number along the top: only what the take itself changes
        film.row(n as f64 / 30.0, 0, y, &mut row);
        for (to, from) in out.iter_mut().zip(&row) {
            *to = (f32::from(*from) / 255.0).powf(2.2);
        }
    }
    Some(img)
}

/// Whether pictures `n` and `n + 1` of a clip of `take` are two different ones.
fn differ(take: Take, n: i64) -> bool {
    // another file each time, so that nothing kept answers
    static FILE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 50);
    let stamp = FILE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (a, b) = (picture(take, n).unwrap(), picture(take, n + 1).unwrap());
    let beside = |m: i64| picture(take, m).map_or(Neighbour::End, |img| Neighbour::Picture(Tick(m), img));
    two_pictures(stamp, (Tick(n), &a), (Tick(n + 1), &b), |k| beside(n - 1 - k as i64), |k| beside(n + 2 + k as i64)).0
}

/// The moment between pictures 14 and 15.
const AT: f64 = 14.5 / 30.0;

#[test]
fn another_shot_is_two_pictures() {
    for take in [
        Take::HardCut { at: AT },
        Take::JumpCut { at: AT, by: 500.0 },
        Take::PunchIn { at: AT, by: 1.2 },
        Take::TitleJump { at: AT },
        Take::FromBlack { at: AT },
        Take::ToBlack { at: AT },
        Take::Flash { from: AT, to: 1.0 },
        Take::Exposure { at: AT, before: 0.4, after: 1.0 },
    ] {
        assert!(differ(take, 14), "{take:?}");
    }
}

#[test]
fn movement_and_light_are_one_picture() {
    for take in [Take::Plain, Take::Pan { speed: 600.0 }, Take::Wave, Take::Lamp, Take::Dissolve { from: 0.0, to: 2.0 }, Take::FadeIn { from: 0.0, to: 2.0 }] {
        assert!(!differ(take, 14), "{take:?}");
    }
}

#[test]
fn only_the_pair_across_a_cut_is_two_pictures() {
    let take = Take::HardCut { at: AT };
    assert!(!differ(take, 13));
    assert!(!differ(take, 15));
}

#[test]
fn a_cut_after_the_first_picture_of_a_clip_is_found() {
    assert!(differ(Take::JumpCut { at: 0.5 / 30.0, by: 500.0 }, 0));
}
