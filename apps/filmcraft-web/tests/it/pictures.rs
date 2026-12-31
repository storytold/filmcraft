//! The browser can pass a presentation time without producing a picture.
#[path = "../../src/webcodecs/pictures.rs"]
mod rules;
use rules::{Attempt, Picture, finish, trim};
use std::collections::BTreeMap;

fn first_group() -> Attempt {
    Attempt { start: 0, start_pts: 30, sample: 2, pts: 10, next: 4, latest: 30, copying: 0, flushing: false, drained: false }
}

#[test]
fn a_first_group_leading_picture_finishes_without_a_later_substitute() {
    let mut frames = BTreeMap::from([(30, Picture::Decoded(3))]);
    assert!(finish(&mut frames, first_group()));
    for _ in 0..3 {
        assert_eq!(frames.get(&10).map(Picture::answer), Some(None), "an answered request does not restart the decoder");
    }
}

#[test]
fn a_late_copy_is_not_a_hole_and_eviction_allows_a_new_decode() {
    let mut frames = BTreeMap::from([(30, Picture::Decoded(3))]);
    assert!(!finish(&mut frames, Attempt { copying: 1, ..first_group() }));
    assert!(!frames.contains_key(&10));
    frames.insert(10, Picture::Decoded(1));
    assert!(finish(&mut frames, first_group()));
    assert_eq!(frames[&10].answer(), Some(1));
    trim(&mut frames, 30, None, 1);
    assert!(!frames.contains_key(&10));
}

#[test]
fn only_a_complete_attempt_can_answer_a_missing_picture() {
    let mut frames = BTreeMap::from([(0, Picture::Decoded(0)), (8, Picture::Decoded(1)), (30, Picture::Decoded(3))]);
    assert!(!finish(&mut frames, Attempt { next: 2, ..first_group() }));
    assert!(!finish(&mut frames, Attempt { latest: 8, ..first_group() }));
    assert!(finish(&mut frames, Attempt { start: 1, ..first_group() }));
    assert!(!frames.contains_key(&10), "leading pictures at a later keyframe may need an earlier start");
    assert!(finish(&mut frames, Attempt { start: 1, start_pts: 5, ..first_group() }));
    assert_eq!(frames[&10].answer(), Some(1), "use the closest earlier picture");
}

#[test]
fn a_flush_can_settle_the_last_picture_but_must_wait_for_copies() {
    let mut frames = BTreeMap::from([(8, Picture::Decoded(1))]);
    assert!(!finish(&mut frames, Attempt { flushing: true, ..first_group() }));
    let last = Attempt { latest: 8, drained: true, ..first_group() };
    assert!(!finish(&mut frames, Attempt { copying: 1, ..last }));
    assert!(finish(&mut frames, last));
    assert_eq!(frames[&10].answer(), Some(1));
    frames.insert(i64::MIN, Picture::Decoded(0));
    trim(&mut frames, i64::MAX, None, 2);
    assert_eq!(frames.len(), 2);
}

#[test]
fn collecting_for_a_distant_thumbnail_preserves_the_pending_predecessor() {
    let mut frames: BTreeMap<_, _> = (0..40).chain(90..100).map(|p| (p, Picture::Decoded(p))).collect();
    let target = Attempt { start: 90, start_pts: 90, sample: 100, pts: 100, next: 102, latest: 101, ..first_group() };
    assert!(!finish(&mut frames, Attempt { copying: 1, ..target }));
    trim(&mut frames, 0, Some(target.pts), 40);
    assert_eq!(frames.len(), 40);
    assert_eq!(frames[&0].answer(), Some(0));
    frames.insert(101, Picture::Decoded(101));
    assert!(finish(&mut frames, target));
    trim(&mut frames, 0, Some(target.pts), 40);
    assert_eq!(frames.len(), 40);
    assert_eq!(frames[&100].answer(), Some(99));
}
