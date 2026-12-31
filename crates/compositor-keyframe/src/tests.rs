use super::*;

fn s(x: f64) -> Tick {
    Tick::from_seconds_f64(x)
}

#[test]
fn missing_spatial_keys_have_no_tangents_or_length() {
    let keys = vec![Keyframe::new(s(0.0), Value::Vec2([0.0, 0.0]))];
    for i in [1, usize::MAX] {
        assert_eq!(spatial_tangents(&keys, i), ([0.0; 3], [0.0; 3]));
        assert_eq!(spatial_segment_length(&keys, i), 0.0);
    }
    assert_eq!(spatial_tangents(&[], 0), ([0.0; 3], [0.0; 3]));
    assert_eq!(spatial_segment_length(&[], usize::MAX), 0.0);
}

#[test]
fn time_reverse_handles_deserialized_tick_extremes() {
    // Tick's public serde representation can contain values beyond from_seconds_f64's cap.
    for (first, last) in [(i64::MIN, i64::MIN + 10), (i64::MAX - 10, i64::MAX), (i64::MIN, i64::MAX)] {
        let mut keys = vec![Keyframe::new(Tick(first), Value::Scalar(1.0)), Keyframe::new(Tick(last), Value::Scalar(2.0))];
        time_reverse(&mut keys, false);
        assert_eq!(keys[0].time, Tick(first));
        assert_eq!(keys[0].value, Value::Scalar(2.0));
        assert_eq!(keys[1].time, Tick(last));
        assert_eq!(keys[1].value, Value::Scalar(1.0));
        time_reverse(&mut keys, false);
        assert_eq!(keys[0].value, Value::Scalar(1.0));
    }
}

#[test]
fn roving_handles_deserialized_tick_extremes() {
    let mut keys = vec![
        Keyframe::new(Tick(i64::MIN), Value::Vec2([0.0, 0.0])),
        Keyframe::new(Tick(10), Value::Vec2([50.0, 0.0])),
        Keyframe::new(Tick(i64::MAX), Value::Vec2([100.0, 0.0])),
    ];
    for key in &mut keys {
        key.spatial_auto = false;
    }
    keys[1].roving = true;
    assert!(retime_roving(&mut keys, true));
    assert_eq!(keys[1].time, Tick::ZERO);
}

#[test]
fn replacing_key_preserves_spatial_metadata() {
    let mut key = Keyframe::new(s(1.0), Value::Vec2([20.0, 30.0]));
    key.roving = true;
    key.spatial_continuous = true;
    let mut keys = vec![key];
    set_key(&mut keys, Keyframe::new(s(1.0), Value::Vec2([40.0, 50.0])));
    assert!(keys[0].roving);
    assert!(keys[0].spatial_continuous);
    assert_eq!(keys[0].value, Value::Vec2([40.0, 50.0]));
}

#[test]
fn temporal_ease_matches_live_ae_with_overlapping_influences() {
    // Original Rotation probe via AEsync 2.0.4, AE 26.3x87, 2026-10-05.
    // AE retains each handle's requested influence even when their sum exceeds 100%.
    for (from, to, out_speed, out_inf, in_speed, in_inf, samples) in [
        (0.0, 100.0, 0.0, 0.8, 0.0, 0.8, [(0.1, 0.59243939036327), (0.25, 4.76438030608764), (0.4, 18.4284394271562), (0.75, 95.2356196939123)]),
        (0.0, 100.0, 20.0, 0.8, 80.0, 0.6, [(0.1, 2.25754942621577), (0.25, 6.99841889412931), (0.4, 14.9334636959052), (0.75, 73.8196785378389)]),
        (100.0, 0.0, -20.0, 0.6, -80.0, 0.8, [(0.1, 97.6395466334594), (0.25, 91.597048571292), (0.4, 74.5367957474338), (0.75, 22.3789127753126)]),
    ] {
        let mut a = Keyframe::new(s(0.0), Value::Scalar(from));
        let mut b = Keyframe::new(s(1.0), Value::Scalar(to));
        a.out_interp = Interp::Bezier;
        b.in_interp = Interp::Bezier;
        a.out_ease = vec![Ease { speed: out_speed, influence: out_inf }];
        b.in_ease = vec![Ease { speed: in_speed, influence: in_inf }];
        for (time, expected) in samples {
            let value = evaluate(&[a.clone(), b.clone()], s(time), false).unwrap().as_f64();
            assert!((value - expected).abs() < 1e-7, "{time}: {value} != {expected}");
            let normalized = ease_progress(out_speed / (to - from), out_inf, in_speed / (to - from), in_inf, time);
            assert!((from + normalized * (to - from) - expected).abs() < 1e-7);
        }
    }
}

#[test]
fn maximum_influence_resolves_flat_midpoint_time_curve() {
    for time in [0.5 - 1e-9, 0.5 - 1e-12, 0.5, 0.5 + 1e-12, 0.5 + 1e-9] {
        // At 100%/100%, x = 0.5 + 4*(u - 0.5)^3 exactly.
        let u = 0.5 + ((time - 0.5) / 4.0_f64).cbrt();
        let expected = bez(0.0, 0.0, 1.0, 1.0, u);
        let actual = ease_progress(0.0, 1.0, 0.0, 1.0, time);
        assert!((actual - expected).abs() < 1e-10, "{time}: {actual} != {expected}");
    }
}

/// Keyed Orientation moves along the shortest arc, eased in time, as After Effects 2026 reads
/// it back (cases 802 and 803: keys [0,0,0] at 0 s and [60,80,40] at 2 s).
#[test]
fn keyed_orientation_matches_after_effects() {
    let close = |v: Value, e: [f64; 3]| {
        let v = v.as_vec3();
        assert!((0..3).all(|i| (v[i] - e[i]).abs() < 2e-3), "{v:?} vs {e:?}");
    };
    let lin = vec![Keyframe::new(s(0.0), Value::Vec3([0.0; 3])), Keyframe::new(s(2.0), Value::Vec3([60.0, 80.0, 40.0]))];
    close(evaluate_orientation(&lin, s(0.5)).unwrap(), [16.9201, 16.0688, 16.0629]);
    close(evaluate_orientation(&lin, s(1.0)).unwrap(), [30.6186, 35.7617, 28.4317]);
    close(evaluate_orientation(&lin, s(2.0)).unwrap(), [60.0, 80.0, 40.0]);
    // A middle key reads back as stored (not as another angle triple of the same rotation).
    let three =
        vec![Keyframe::new(s(0.0), Value::Vec3([0.0; 3])), Keyframe::new(s(1.0), Value::Vec3([0.0, 120.0, 0.0])), Keyframe::new(s(2.0), Value::Vec3([0.0; 3]))];
    assert_eq!(evaluate_orientation(&three, s(1.0)), Some(Value::Vec3([0.0, 120.0, 0.0])));
    // Easy ease (AE's preset: speed 0, influence 33 %) on both keys.
    let ease = |k: Keyframe| {
        let mut k = k.eased();
        k.in_ease = vec![Ease { speed: 0.0, influence: 0.33 }];
        k.out_ease = vec![Ease { speed: 0.0, influence: 0.33 }];
        k
    };
    let eased: Vec<Keyframe> = lin.into_iter().map(ease).collect();
    close(evaluate_orientation(&eased, s(0.5)).unwrap(), [11.0974, 9.5750, 10.5916]);
    close(evaluate_orientation(&eased, s(1.0)).unwrap(), [30.6186, 35.7617, 28.4317]);
    close(evaluate_orientation(&eased, s(1.5)).unwrap(), [47.6915, 65.7590, 40.3338]);
    // Hold keys and other value types.
    let held = vec![Keyframe::new(s(0.0), Value::Vec3([1.0, 2.0, 3.0])).hold(), Keyframe::new(s(1.0), Value::Vec3([0.0; 3]))];
    close(evaluate_orientation(&held, s(0.5)).unwrap(), [1.0, 2.0, 3.0]);
    let scalar = vec![Keyframe::new(s(0.0), Value::Scalar(0.0)), Keyframe::new(s(1.0), Value::Scalar(10.0))];
    assert_eq!(evaluate_orientation(&scalar, s(0.5)), Some(Value::Scalar(5.0)));
    assert_eq!(evaluate_orientation(&[], s(0.5)), None);
}

#[test]
fn orientation_uses_only_unmuted_keys_for_rotations_and_auto_ease() {
    let mut keys: Vec<_> = [15.0, 0.0, 90.0, 20.0, 80.0, 60.0]
        .into_iter()
        .enumerate()
        .map(|(i, angle)| {
            let mut k = Keyframe::new(s(i as f64), Value::Vec3([0.0, angle, 0.0])).eased();
            k.auto_bezier = true;
            k.muted = matches!(i, 0 | 2 | 5);
            k
        })
        .collect();
    let active: Vec<_> = keys.iter().filter(|k| !k.muted).cloned().collect();
    for t in [0.0, 1.5, 2.0, 2.5, 3.5, 5.0] {
        assert_eq!(evaluate_orientation(&keys, s(t)), evaluate_orientation(&active, s(t)), "at {t}");
    }
    keys.iter_mut().for_each(|k| k.muted = true);
    assert_eq!(evaluate_orientation(&keys, s(2.0)), None);
}

/// M13.15: agents set gradients as plain JSON, not only the tagged form `get` returns.
#[test]
fn gradients_coerce_from_plain_json() {
    let g = Value::Gradient(Gradient::default());
    let plain = serde_json::json!({"colors": [[0, [0, 0.5, 1, 1]], [1, "#ffff00"]], "opacities": [[0, 1], [1, 0.5]]});
    let Some(Value::Gradient(a)) = g.coerce_json(&plain) else { panic!("object form") };
    assert_eq!(a.colors, vec![(0.0, [0.0, 0.5, 1.0, 1.0]), (1.0, [1.0, 1.0, 0.0, 1.0])]);
    assert_eq!(a.opacities, vec![(0.0, 1.0), (1.0, 0.5)]);
    let Some(Value::Gradient(b)) = g.coerce_json(&serde_json::json!(["#ff0000", "#00ff00", "#0000ff"])) else { panic!("list form") };
    assert_eq!(b.colors.iter().map(|c| c.0).collect::<Vec<_>>(), vec![0.0, 0.5, 1.0]);
    assert_eq!(b.opacities.len(), 3);
    // The tagged form (what prop.get returns) still round-trips.
    assert_eq!(g.coerce_json(&g.to_json()), Some(g.clone()));
    assert_eq!(g.coerce_json(&serde_json::json!(5)), None);
}

/// #612: the gradient editor samples a new stop from its own track only. `sample` multiplies
/// in the opacity stops, so feeding its alpha into a colour stop would apply 50% twice (25%).
#[test]
fn gradient_tracks_sample_separately() {
    let g = Gradient { colors: vec![(0.0, [1.0, 0.0, 0.0, 0.8]), (1.0, [0.0, 0.0, 1.0, 0.4])], opacities: vec![(0.0, 0.5), (1.0, 0.5)] };
    let c = g.color_at(0.5);
    assert!((c[0] - 0.5).abs() < 1e-6 && (c[2] - 0.5).abs() < 1e-6, "{c:?}");
    assert!((c[3] - 0.6).abs() < 1e-6, "the colour track's own alpha, without opacity: {c:?}");
    assert!((g.opacity_at(0.5) - 0.5).abs() < 1e-6);
    assert!((g.sample(0.5)[3] - 0.3).abs() < 1e-6, "sample still applies opacity once");
    // A stop added at 50% from the opacity track keeps 50%: sampled again, it is still 50%.
    let mut with_stop = g.clone();
    with_stop.opacities.insert(1, (0.5, g.opacity_at(0.5)));
    assert!((with_stop.opacity_at(0.5) - 0.5).abs() < 1e-6);
    assert!((with_stop.sample(0.5)[3] - 0.3).abs() < 1e-6, "adding a stop doesn't change the look");
    // Outside the stops, and with none: the ends hold, and an empty track is opaque white.
    assert_eq!(g.color_at(-1.0), [1.0, 0.0, 0.0, 0.8]);
    assert_eq!(g.color_at(2.0), [0.0, 0.0, 1.0, 0.4]);
    let empty = Gradient { colors: vec![], opacities: vec![] };
    assert_eq!((empty.color_at(0.3), empty.opacity_at(0.3)), ([1.0; 4], 1.0));
}

/// A gradient's stop count multiplies every painted pixel's sampling: plain JSON with more than
/// `MAX_GRADIENT_STOPS` is refused, and a longer stored list is sampled through its first ones.
#[test]
fn gradient_stop_count_is_bounded() {
    use crate::value::MAX_GRADIENT_STOPS;
    let g = Value::Gradient(Gradient::default());
    let many: Vec<serde_json::Value> = (0..=MAX_GRADIENT_STOPS).map(|_| serde_json::json!("#ff0000")).collect();
    assert_eq!(g.coerce_json(&serde_json::Value::Array(many.clone())), None);
    assert!(g.coerce_json(&serde_json::Value::Array(many[..MAX_GRADIENT_STOPS].to_vec())).is_some());
    let ops: Vec<serde_json::Value> = (0..=MAX_GRADIENT_STOPS).map(|i| serde_json::json!([i as f64 / MAX_GRADIENT_STOPS as f64, 1.0])).collect();
    assert_eq!(g.coerce_json(&serde_json::json!({"colors": ["#000000", "#ffffff"], "opacities": ops})), None);
    // The tagged (typed) form is bounded the same way.
    let tagged = Value::Gradient(Gradient { colors: (0..=MAX_GRADIENT_STOPS).map(|i| (i as f64, [0.0; 4])).collect(), opacities: vec![(0.0, 1.0)] });
    assert_eq!(g.coerce_json(&tagged.to_json()), None);
    // A stored gradient with a huge tail: stops past the limit don't take part in sampling.
    let mut colors: Vec<(f64, [f32; 4])> = (0..MAX_GRADIENT_STOPS).map(|i| (i as f64 / MAX_GRADIENT_STOPS as f64 * 0.5, [0.0, 0.0, 0.0, 1.0])).collect();
    colors.extend((0..100_000).map(|_| (1.0, [1.0, 1.0, 1.0, 1.0])));
    let big = Gradient { colors, opacities: vec![(0.0, 1.0)] };
    assert_eq!(big.sample(1.0), [0.0, 0.0, 0.0, 1.0]);
}

/// #612: the editor saves the typed form, so one colour stop (which the plain JSON parser
/// rejects) and each stop's RGBA come back exactly.
#[test]
fn typed_gradient_round_trips_one_stop_and_rgba() {
    let one = Value::Gradient(Gradient { colors: vec![(0.25, [0.1, 0.2, 0.3, 0.7])], opacities: vec![(0.0, 1.0), (0.6, 0.35)] });
    let cur = Value::Gradient(Gradient::default());
    assert_eq!(cur.coerce_json(&one.to_json()), Some(one.clone()));
    assert_eq!(cur.coerce_json(&serde_json::json!({"colors": [[0.25, [0.1, 0.2, 0.3, 0.7]]]})), None, "plain JSON needs two colours");
}

/// The sampler walks gradient stops in ascending position, so a gradient whose stops arrive in
/// another order has to be sorted when it is read: it must look like the same stops in order.
#[test]
fn plain_gradient_opacity_stops_in_any_order_sample_alike() {
    let g = Value::Gradient(Gradient::default());
    let make = |ops: serde_json::Value| g.coerce_json(&serde_json::json!({"colors": ["#ffffff", "#ffffff"], "opacities": ops}));
    let (reversed, ascending) = (make(serde_json::json!([[1, 1], [0, 0]])), make(serde_json::json!([[0, 0], [1, 1]])));
    assert_eq!(reversed, ascending);
    let Some(Value::Gradient(r)) = reversed else { panic!("plain gradient") };
    assert!((r.sample(0.5)[3] - 0.5).abs() < 1e-6, "{r:?}");
}

/// The typed form (what prop.get returns, and what scripts may send back) sorts both tracks.
#[test]
fn tagged_gradient_stops_in_any_order_sample_alike() {
    let g = Value::Gradient(Gradient::default());
    let unordered = Gradient { colors: vec![(1.0, [0.0, 0.0, 1.0, 1.0]), (0.0, [1.0, 0.0, 0.0, 1.0])], opacities: vec![(1.0, 1.0), (0.0, 0.0)] };
    let Some(Value::Gradient(t)) = g.coerce_json(&Value::Gradient(unordered).to_json()) else { panic!("tagged gradient") };
    assert_eq!(t.colors, vec![(0.0, [1.0, 0.0, 0.0, 1.0]), (1.0, [0.0, 0.0, 1.0, 1.0])]);
    assert_eq!(t.opacities, vec![(0.0, 0.0), (1.0, 1.0)]);
    let mid = t.sample(0.5);
    assert!((mid[0] - 0.5).abs() < 1e-6 && (mid[3] - 0.5).abs() < 1e-6, "{mid:?}");
}

/// Sorting is stable: opacity stops at one position keep the order they were given in, in both
/// forms, so a hard edge (full, then none, at 0.5) stays a hard edge after an earlier stop moves.
#[test]
fn gradient_opacity_stops_at_one_position_keep_their_order() {
    let g = Value::Gradient(Gradient::default());
    let given = [(0.5, 1.0_f32), (0.5, 0.0), (0.0, 1.0)];
    let plain = serde_json::json!({"colors": ["#ffffff", "#ffffff"], "opacities": given});
    let tagged = Value::Gradient(Gradient { colors: vec![(0.0, [1.0; 4]), (1.0, [1.0; 4])], opacities: given.to_vec() }).to_json();
    for (form, json) in [("plain", plain), ("tagged", tagged)] {
        let Some(Value::Gradient(r)) = g.coerce_json(&json) else { panic!("{form} gradient") };
        assert_eq!(r.opacities, vec![(0.0, 1.0), (0.5, 1.0), (0.5, 0.0)], "{form}");
        assert_eq!((r.sample(0.25)[3], r.sample(0.75)[3]), (1.0, 0.0), "{form}");
    }
}

/// `-0.0` and `0.0` are one position, so stops given at them keep their order too (a plain total
/// order would put the `-0.0` stop first and flip which of the two the sampler reads at 0).
#[test]
fn gradient_stops_at_signed_zero_keep_their_order() {
    let g = Value::Gradient(Gradient::default());
    let plain = serde_json::json!({"colors": [[0.0, "#ff0000"], [-0.0, "#0000ff"], [1.0, "#ffffff"]], "opacities": [[0.0, 1.0], [-0.0, 0.0], [1.0, 1.0]]});
    let tagged = Value::Gradient(Gradient {
        colors: vec![(0.0, [1.0, 0.0, 0.0, 1.0]), (-0.0, [0.0, 0.0, 1.0, 1.0]), (1.0, [1.0; 4])],
        opacities: vec![(0.0, 1.0), (-0.0, 0.0), (1.0, 1.0)],
    })
    .to_json();
    for (form, json) in [("plain", plain), ("tagged", tagged)] {
        let Some(Value::Gradient(r)) = g.coerce_json(&json) else { panic!("{form} gradient") };
        assert_eq!(r.opacities.iter().map(|s| s.1).collect::<Vec<_>>(), vec![1.0, 0.0, 1.0], "{form}");
        assert_eq!(r.colors.iter().map(|s| s.1[0]).collect::<Vec<_>>(), vec![1.0, 0.0, 1.0], "{form}");
        assert_eq!(r.sample(0.0)[3], 1.0, "{form}");
    }
}

#[test]
fn linear_and_hold() {
    let keys = vec![Keyframe::new(s(0.0), Value::Scalar(0.0)), Keyframe::new(s(2.0), Value::Scalar(100.0))];
    assert_eq!(evaluate(&keys, s(1.0), false), Some(Value::Scalar(50.0)));
    assert_eq!(evaluate(&keys, s(-1.0), false), Some(Value::Scalar(0.0)));
    assert_eq!(evaluate(&keys, s(3.0), false), Some(Value::Scalar(100.0)));
    let held = vec![Keyframe::new(s(0.0), Value::Scalar(0.0)).hold(), Keyframe::new(s(2.0), Value::Scalar(100.0))];
    assert_eq!(evaluate(&held, s(1.999), false), Some(Value::Scalar(0.0)));
}

#[test]
fn hold_key_keeps_its_incoming_segment_linear() {
    // Hold on the second key (in and out, as KeyframeInterpolationType.HOLD sets it) holds
    // what comes after it, not the linear motion into it.
    let keys = vec![Keyframe::new(s(0.0), Value::Scalar(0.0)), Keyframe::new(s(2.0), Value::Scalar(100.0)).hold()];
    assert_eq!(evaluate(&keys, s(0.5), false), Some(Value::Scalar(25.0)));
    let keys = vec![Keyframe::new(s(0.0), Value::Vec2([0.0, 0.0])), Keyframe::new(s(2.0), Value::Vec2([100.0, 0.0])).hold()];
    let p = evaluate(&keys, s(0.5), true).unwrap().as_vec2();
    assert!((p[0] - 25.0).abs() < 0.01, "{p:?}");
}

#[test]
fn easy_ease_is_symmetric_and_slow_at_ends() {
    let keys = vec![Keyframe::new(s(0.0), Value::Scalar(0.0)).eased(), Keyframe::new(s(1.0), Value::Scalar(100.0)).eased()];
    let mid = evaluate(&keys, s(0.5), false).unwrap().as_f64();
    assert!((mid - 50.0).abs() < 1e-6, "{mid}");
    let early = evaluate(&keys, s(0.1), false).unwrap().as_f64();
    assert!(early < 10.0 && early > 0.0, "{early}");
    let v0 = velocity(&keys, s(0.01), false)[0];
    let vm = velocity(&keys, s(0.5), false)[0];
    assert!(v0 < vm);
}

#[test]
fn bezier_with_linear_speed_matches_linear() {
    let mut a = Keyframe::new(s(0.0), Value::Scalar(0.0));
    let mut b = Keyframe::new(s(2.0), Value::Scalar(100.0));
    a.out_interp = Interp::Bezier;
    b.in_interp = Interp::Bezier;
    a.out_ease = vec![Ease { speed: 50.0, influence: 1.0 / 3.0 }];
    b.in_ease = vec![Ease { speed: 50.0, influence: 1.0 / 3.0 }];
    let keys = vec![a, b];
    for i in 0..=20 {
        let t = i as f64 * 0.1;
        let v = evaluate(&keys, s(t), false).unwrap().as_f64();
        assert!((v - 50.0 * t).abs() < 1e-6, "{t} {v}");
    }
}

/// A linear side next to an eased one keeps the segment's average speed at 16.67 %
/// influence. After Effects time-remap read-backs (a square at x = 50 + 455 * remap): out of
/// a key at 2 s (3.5, speed 0, influence 50 %) into a linear key at 4 s (0.5) the remap is
/// 3.290 at 2.5 s and 2.657 at 3 s (33.3 % gave 3.308 and 2.629).
#[test]
fn a_linear_side_next_to_an_eased_side_matches_after_effects() {
    let mut a = Keyframe::new(s(2.0), Value::Scalar(3.5));
    a.out_interp = Interp::Bezier;
    a.out_ease = vec![Ease { speed: 0.0, influence: 0.5 }];
    let keys = vec![a, Keyframe::new(s(4.0), Value::Scalar(0.5))];
    for (t, ae) in [(2.5, 3.290), (3.0, 2.657)] {
        let v = evaluate(&keys, s(t), false).unwrap().as_f64();
        // AE's square edge is read to the pixel: 1 px = 1 / 455 of remap.
        assert!((v - ae).abs() < 2.0 / 455.0, "{t}: {v} vs {ae}");
    }
    // The mirror case: a linear out into an eased in.
    let mut b = Keyframe::new(s(4.0), Value::Scalar(0.5));
    b.in_interp = Interp::Bezier;
    b.in_ease = vec![Ease { speed: 0.0, influence: 0.5 }];
    let mirror = vec![Keyframe::new(s(2.0), Value::Scalar(3.5)), b];
    let v = evaluate(&mirror, s(3.5), false).unwrap().as_f64();
    assert!((v - (4.0 - 3.290)).abs() < 2.0 / 455.0, "{v}");
    assert_eq!(side_ease(&keys, 1, 0, false, false).map(|e| e.influence), Some(LINEAR_SIDE_INFLUENCE));
}

/// Keyed Orientation shapes a linear side next to an eased one as a scalar property does
/// (`LINEAR_SIDE_INFLUENCE`): about one axis the shortest arc is the angle itself, so the
/// orientation follows the same curve as a scalar with the same keys (CodeRabbit on #1876).
#[test]
fn orientation_linear_side_next_to_an_eased_side_matches_a_scalar() {
    let ease = vec![Ease { speed: 0.0, influence: 0.5 }];
    let (mut a, mut sa) = (Keyframe::new(s(2.0), Value::Vec3([0.0, 0.0, 0.0])), Keyframe::new(s(2.0), Value::Scalar(0.0)));
    for k in [&mut a, &mut sa] {
        k.out_interp = Interp::Bezier;
        k.out_ease = ease.clone();
    }
    let orient = vec![a, Keyframe::new(s(4.0), Value::Vec3([0.0, 0.0, 90.0]))];
    let scalar = vec![sa, Keyframe::new(s(4.0), Value::Scalar(90.0))];
    // The mirror: a linear out into an eased in.
    let (mut b, mut sb) = (Keyframe::new(s(4.0), Value::Vec3([0.0, 0.0, 90.0])), Keyframe::new(s(4.0), Value::Scalar(90.0)));
    for k in [&mut b, &mut sb] {
        k.in_interp = Interp::Bezier;
        k.in_ease = ease.clone();
    }
    let orient_m = vec![Keyframe::new(s(2.0), Value::Vec3([0.0, 0.0, 0.0])), b];
    let scalar_m = vec![Keyframe::new(s(2.0), Value::Scalar(0.0)), sb];
    for (o, sc) in [(&orient, &scalar), (&orient_m, &scalar_m)] {
        for t in [2.25, 2.5, 3.0, 3.5, 3.75] {
            let Some(Value::Vec3(v)) = evaluate_orientation(o, s(t)) else { panic!("orientation at {t}") };
            let want = evaluate(sc, s(t), false).unwrap().as_f64();
            assert!((v[2] - want).abs() < 1e-6 && v[0].abs() < 1e-9 && v[1].abs() < 1e-9, "{t}: {v:?} vs {want}");
        }
    }
}

/// #456: along a curved spatial path with linear (constant-speed) keys the speed graph is
/// flat, not a sawtooth from a piecewise-linear arc-length table.
#[test]
fn spatial_curved_path_has_smooth_constant_speed() {
    let mut a = Keyframe::new(s(0.0), Value::Vec2([0.0, 0.0]));
    let mut b = Keyframe::new(s(2.0), Value::Vec2([400.0, 0.0]));
    a.spatial_auto = false;
    b.spatial_auto = false;
    a.spatial_out = [50.0, -300.0, 0.0];
    b.spatial_in = [80.0, 250.0, 0.0];
    let keys = vec![a, b];
    let len = spatial_segment_length(&keys, 0);
    let speeds: Vec<f64> = (1..400).map(|i| speed(&keys, s(i as f64 * 0.005), true)).collect();
    for v in &speeds {
        assert!((v - len / 2.0).abs() < 1e-3 * len, "speed {v} vs {}", len / 2.0);
    }
}

#[test]
fn spatial_auto_bezier_passes_through_keys() {
    let keys = vec![
        Keyframe::new(s(0.0), Value::Vec2([0.0, 0.0])),
        Keyframe::new(s(1.0), Value::Vec2([100.0, 100.0])),
        Keyframe::new(s(2.0), Value::Vec2([200.0, 0.0])),
    ];
    let p = evaluate(&keys, s(1.0), true).unwrap().as_vec2();
    assert_eq!(p, [100.0, 100.0]);
    // Curved: the midpoint of the first segment lies off the straight line.
    let m = evaluate(&keys, s(0.5), true).unwrap().as_vec2();
    assert!((m[0] - m[1]).abs() > 1.0, "{m:?}");
}

/// #880: a motion path whose arc length overflows (huge coordinates, as the Position field
/// accepts) or is NaN evaluates without panicking: scrubbing over it crashed the app.
#[test]
fn overflowing_or_nan_motion_paths_evaluate() {
    let paths = [
        [[-1.7e308, 0.0], [1.7e308, 0.0], [-1.7e308, 5.0]],
        [[0.0, 0.0], [f64::NAN, 10.0], [20.0, 0.0]],
        [[f64::INFINITY, 0.0], [0.0, f64::NEG_INFINITY], [20.0, 0.0]],
    ];
    for path in paths {
        let mut keys: Vec<Keyframe> = path.iter().enumerate().map(|(i, &v)| Keyframe::new(s(i as f64 * 2.0), Value::Vec2(v))).collect();
        for eased in [false, true] {
            if eased {
                keys = keys.into_iter().map(Keyframe::eased).collect();
            }
            for f in 0..=40 {
                let t = s(f as f64 * 0.1);
                assert!(evaluate(&keys, t, true).is_some());
                let _ = speed(&keys, t, true);
            }
        }
    }
}

#[test]
fn spatial_auto_bezier_tangents_follow_after_effects() {
    // Measured on After Effects 26.3 with original paths (docs/fidelity/README.md): each
    // auto-Bezier key's out tangent is (next - previous) / 6 and its in tangent the mirror,
    // whatever the key times. End keys use their one neighbour: (neighbour - key) / 6.
    let p = [[40.0, 300.0, 0.0], [260.0, 80.0, 20.0], [700.0, 420.0, -40.0], [1100.0, 150.0, 0.0]];
    let mut keys: Vec<Keyframe> = [0.0, 0.2, 1.5, 1.8].iter().zip(p).map(|(&t, v)| Keyframe::new(s(t), Value::Vec3(v))).collect();
    let sixth = |a: [f64; 3], b: [f64; 3]| [(b[0] - a[0]) / 6.0, (b[1] - a[1]) / 6.0, (b[2] - a[2]) / 6.0];
    let neg = |v: [f64; 3]| [-v[0], -v[1], -v[2]];
    let close = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9);
    let want = [sixth(p[0], p[1]), sixth(p[0], p[2]), sixth(p[1], p[3]), sixth(p[2], p[3])];
    for (i, out) in want.into_iter().enumerate() {
        let (tin, tout) = spatial_tangents(&keys, i);
        assert!(close(tout, out) && close(tin, neg(out)), "key {i}: {tin:?} {tout:?}");
    }
    // Moving a key in time leaves every tangent as it was.
    keys[1].time = s(1.2);
    assert!(close(spatial_tangents(&keys, 1).1, sixth(p[0], p[2])));
    // A key between two coincident neighbours, and a lone key, have none.
    let still = [[5.0, 5.0], [9.0, 1.0], [5.0, 5.0]].iter().enumerate().map(|(i, &v)| Keyframe::new(s(i as f64), Value::Vec2(v))).collect::<Vec<_>>();
    assert_eq!(spatial_tangents(&still, 1), ([0.0; 3], [0.0; 3]));
    assert_eq!(spatial_tangents(&still[..1], 0), ([0.0; 3], [0.0; 3]));
}

#[test]
fn auto_spatial_holds_between_identical_keys() {
    let path = [(0.0, [0.0, 540.0]), (0.6, [400.0, 540.0]), (4.4, [400.0, 540.0]), (5.0, [0.0, 540.0])];
    for eased in [false, true] {
        let keys: Vec<Keyframe> = path
            .iter()
            .map(|&(t, v)| {
                let k = Keyframe::new(s(t), Value::Vec2(v));
                if eased { k.eased() } else { k }
            })
            .collect();
        assert_eq!(spatial_tangents(&keys, 1).1, [0.0; 3]);
        assert_eq!(spatial_tangents(&keys, 2).0, [0.0; 3]);
        for t in [0.7, 1.0, 2.5, 4.0, 4.3] {
            let p = evaluate(&keys, s(t), true).unwrap().as_vec3();
            assert!((p[0] - 400.0).abs() < 1e-6 && (p[1] - 540.0).abs() < 1e-6, "eased={eased} t={t} p={p:?}");
        }
    }
}

#[test]
fn set_key_replaces_same_time() {
    let mut keys = vec![];
    set_key(&mut keys, Keyframe::new(s(1.0), Value::Scalar(1.0)).eased());
    set_key(&mut keys, Keyframe::new(s(0.0), Value::Scalar(0.0)));
    set_key(&mut keys, Keyframe::new(s(1.0), Value::Scalar(5.0)));
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[1].value, Value::Scalar(5.0));
    assert_eq!(keys[1].in_interp, Interp::Bezier);
}

#[test]
fn colors_and_paths_interpolate() {
    let keys = vec![Keyframe::new(s(0.0), Value::Color([0.0, 0.0, 0.0, 1.0])), Keyframe::new(s(1.0), Value::Color([1.0, 0.5, 0.0, 1.0]))];
    assert_eq!(evaluate(&keys, s(0.5), false).unwrap().as_color(), [0.5, 0.25, 0.0, 1.0]);
    let a = ShapePath::rect([0.0, 0.0], 10.0, 10.0);
    let b = ShapePath::rect([0.0, 0.0], 20.0, 20.0);
    let keys = vec![Keyframe::new(s(0.0), Value::Path(a)), Keyframe::new(s(1.0), Value::Path(b))];
    let v = evaluate(&keys, s(0.5), false).unwrap();
    assert_eq!(v.as_path().unwrap().vertices[0], [-7.5, -7.5]);
}

#[test]
fn roving_keys_get_constant_speed_times() {
    let mut keys = vec![
        Keyframe::new(s(0.0), Value::Vec2([0.0, 0.0])),
        Keyframe::new(s(0.2), Value::Vec2([300.0, 0.0])),
        Keyframe::new(s(2.0), Value::Vec2([400.0, 0.0])),
    ];
    for k in &mut keys {
        k.spatial_auto = false;
    }
    keys[1].roving = true;
    assert!(retime_roving(&mut keys, true));
    // 300 of 400 px → 75 % of the 2 s span.
    assert!((keys[1].time.seconds() - 1.5).abs() < 1e-6, "{}", keys[1].time.seconds());
    let v0 = speed(&keys, s(0.5), true);
    let v1 = speed(&keys, s(1.8), true);
    assert!((v0 - 200.0).abs() < 1.0 && (v1 - 200.0).abs() < 1.0, "{v0} {v1}");
    // First/last keys can't rove.
    keys[0].roving = true;
    retime_roving(&mut keys, true);
    assert!(!keys[0].roving);
}

#[test]
fn roving_keys_never_share_a_time_with_a_fixed_key() {
    // Zero-length last segment (issue #532) and zero-length first segment.
    for xs in [[0.0, 40.0, 120.0, 120.0], [0.0, 0.0, 40.0, 120.0]] {
        let mut keys: Vec<Keyframe> = xs.iter().enumerate().map(|(i, x)| Keyframe::new(s(i as f64), Value::Vec2([*x, 64.0]))).collect();
        for k in &mut keys {
            k.spatial_auto = false;
        }
        keys[1].roving = true;
        keys[2].roving = true;
        retime_roving(&mut keys, true);
        assert!(keys.windows(2).all(|w| w[0].time < w[1].time), "{xs:?}: {:?}", keys.iter().map(|k| k.time).collect::<Vec<_>>());
    }
}

#[test]
fn roving_keys_of_a_non_spatial_property_go_by_value_distance_and_turn_linear() {
    let mut keys = vec![
        Keyframe::new(s(0.0), Value::Vec2([0.0, 0.0])),
        Keyframe::new(s(0.2), Value::Vec2([100.0, 0.0])),
        Keyframe::new(s(2.0), Value::Vec2([100.0, 300.0])),
    ];
    keys[1].roving = true;
    keys[1].in_interp = Interp::Hold;
    keys[1].out_interp = Interp::Hold;
    assert!(retime_roving(&mut keys, false));
    assert!((keys[1].time.seconds() - 0.5).abs() < 1e-6, "{}", keys[1].time.seconds());
    assert_eq!((keys[1].in_interp, keys[1].out_interp), (Interp::Linear, Interp::Linear));
}

#[test]
fn a_straight_sides_handle_aims_at_the_neighbours_control_point() {
    let mut a = Keyframe::new(s(0.0), Value::Vec2([0.0, 0.0]));
    let mut b = Keyframe::new(s(1.0), Value::Vec2([300.0, 0.0]));
    a.spatial_auto = false;
    b.spatial_auto = false;
    b.spatial_in = [0.0, 30.0, 0.0];
    b.spatial_out = [0.0, -30.0, 0.0];
    let (_, tout) = spatial_handles(&[a, b], 0);
    let d = 300.0f64.hypot(30.0);
    let want = [300.0 * 100.0 / d, 30.0 * 100.0 / d, 0.0];
    assert!(tout.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-9), "{tout:?}");
}

#[test]
fn splitting_a_segment_keeps_its_feather_points_in_place() {
    let mut p = ShapePath::polygon(&[[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]], true);
    let f = |segment, t| FeatherPoint { segment, t, radius: 10.0, tension: 0.0 };
    p.feather = vec![f(0, 0.2), f(0, 0.8), f(1, 0.5)];
    p.feather_after_insert(1, Some(0.4));
    let got: Vec<(usize, f64)> = p.feather.iter().map(|f| (f.segment, f.t)).collect();
    let want = [(0, 0.5), (1, 2.0 / 3.0), (2, 0.5)];
    assert!(got.len() == 3 && got.iter().zip(want).all(|(g, w)| g.0 == w.0 && (g.1 - w.1).abs() < 1e-9), "{got:?}");
}

#[test]
fn side_ease_reports_linear_and_eased_sides() {
    let keys = vec![Keyframe::new(s(0.0), Value::Scalar(0.0)), Keyframe::new(s(2.0), Value::Scalar(100.0)).eased()];
    let out = side_ease(&keys, 0, 0, false, true).unwrap();
    assert!((out.speed - 50.0).abs() < 1e-9);
    let inn = side_ease(&keys, 1, 0, false, false).unwrap();
    assert_eq!(inn, Ease::EASY);
    assert!(side_ease(&keys, 0, 0, false, false).is_none());
}

#[test]
fn time_reverse_mirrors_keys() {
    let mut keys =
        vec![Keyframe::new(s(1.0), Value::Scalar(0.0)).eased(), Keyframe::new(s(2.0), Value::Scalar(5.0)), Keyframe::new(s(4.0), Value::Scalar(10.0))];
    keys[0].out_interp = Interp::Hold;
    time_reverse(&mut keys, false);
    assert_eq!(keys.iter().map(|k| k.time.seconds().round() as i64).collect::<Vec<_>>(), vec![1, 3, 4]);
    assert_eq!(keys[0].value, Value::Scalar(10.0));
    assert_eq!(keys[2].in_interp, Interp::Hold);
}

/// #4273: a reversed animation plays the original backwards, so every sample of the reversed keys
/// equals the original at the mirrored time. Value eases are signed slopes (their sign flips);
/// spatial and Orientation eases are speeds along the path or arc (they stay positive).
#[test]
fn time_reverse_keeps_the_eased_curve_shape() {
    let manual = |t: f64, v: Value, out: f64, inn: f64| {
        let mut k = Keyframe::new(s(t), v).eased();
        let n = k.out_ease.len();
        k.out_ease = vec![Ease { speed: out, influence: 1.0 / 3.0 }; n];
        k.in_ease = vec![Ease { speed: inn, influence: 1.0 / 3.0 }; n];
        k
    };
    let assert_mirrored = |keys: &[Keyframe], arc: bool, eval: &dyn Fn(&[Keyframe], Tick) -> Value, tol: f64| {
        let mut rev = keys.to_vec();
        time_reverse(&mut rev, arc);
        let (first, last) = (keys[0].time.0, keys[keys.len() - 1].time.0);
        for i in 1..40 {
            let t = first + (last - first) / 40 * i;
            let (a, b) = (eval(keys, Tick(t)).components(), eval(&rev, Tick(first + last - t)).components());
            assert!(a.iter().zip(&b).all(|(x, y)| (x - y).abs() < tol), "at {i}/40: {a:?} vs reversed {b:?}");
        }
    };
    let value = |keys: &[Keyframe], t: Tick| evaluate(keys, t, false).unwrap_or(Value::Scalar(f64::NAN));
    // The issue's case: 36.25 at 0.25 s must come back at 0.75 s.
    let issue = [manual(0.0, Value::Scalar(0.0), 160.0, 0.0), manual(1.0, Value::Scalar(100.0), 0.0, 40.0)];
    assert!((evaluate(&issue, s(0.25), false).unwrap().as_f64() - 36.25).abs() < 1e-6);
    assert_mirrored(&issue, false, &value, 1e-6);
    // Three keys whose middle key has different in and out speeds.
    let three = [manual(0.0, Value::Scalar(0.0), 20.0, 0.0), manual(1.0, Value::Scalar(50.0), 90.0, -30.0), manual(3.0, Value::Scalar(10.0), 0.0, 5.0)];
    assert_mirrored(&three, false, &value, 1e-6);
    // A non-spatial vector (Scale) whose components move in opposite directions.
    let scale = [manual(0.0, Value::Vec2([0.0, 100.0]), 160.0, 0.0), manual(1.0, Value::Vec2([100.0, 0.0]), 0.0, -40.0)];
    assert_mirrored(&scale, false, &value, 1e-6);
    // A curved motion path with manual tangents and unequal speeds along it.
    let mut path = [manual(0.0, Value::Vec2([0.0, 0.0]), 300.0, 0.0), manual(1.0, Value::Vec2([100.0, 0.0]), 0.0, 60.0)];
    for k in &mut path {
        k.out_ease.truncate(1);
        k.in_ease.truncate(1);
        k.spatial_auto = false;
    }
    path[0].spatial_out = [30.0, 60.0, 0.0];
    path[1].spatial_in = [-20.0, 40.0, 0.0];
    let spatial = |keys: &[Keyframe], t: Tick| evaluate(keys, t, true).unwrap_or(Value::Scalar(f64::NAN));
    assert_mirrored(&path, true, &spatial, 1e-2);
    // Orientation turns at a speed along the shortest arc.
    let mut turn = [manual(0.0, Value::Vec3([0.0; 3]), 200.0, 0.0), manual(1.0, Value::Vec3([80.0, 0.0, 0.0]), 0.0, 30.0)];
    for k in &mut turn {
        k.out_ease.truncate(1);
        k.in_ease.truncate(1);
    }
    let orientation = |keys: &[Keyframe], t: Tick| evaluate_orientation(keys, t).unwrap_or(Value::Scalar(f64::NAN));
    assert_mirrored(&turn, true, &orientation, 1e-6);
}

proptest::proptest! {
    #[test]
    fn eased_values_stay_in_range(t in 0.0f64..1.0, i0 in 0.01f64..1.0, i1 in 0.01f64..1.0) {
        let mut a = Keyframe::new(s(0.0), Value::Scalar(0.0)).eased();
        let mut b = Keyframe::new(s(1.0), Value::Scalar(10.0)).eased();
        a.out_ease = vec![Ease { speed: 0.0, influence: i0 }];
        b.in_ease = vec![Ease { speed: 0.0, influence: i1 }];
        let v = evaluate(&[a, b], s(t), false).unwrap().as_f64();
        proptest::prop_assert!((-1e-9..=10.0 + 1e-9).contains(&v));
    }
}

#[test]
fn muted_keys_are_skipped_by_evaluation() {
    let mut keys = vec![Keyframe::new(s(0.0), Value::Scalar(0.0)), Keyframe::new(s(1.0), Value::Scalar(100.0)), Keyframe::new(s(2.0), Value::Scalar(300.0))];
    let at = |keys: &[Keyframe], t: f64| evaluate(keys, s(t), false).unwrap().as_f64();
    assert!((at(&keys, 0.5) - 50.0).abs() < 1e-9);
    assert!((at(&keys, 1.5) - 200.0).abs() < 1e-9);
    keys[1].muted = true;
    // The 0 → 300 segment now spans 0 → 2 s.
    assert!((at(&keys, 0.5) - 75.0).abs() < 1e-9);
    assert!((at(&keys, 1.0) - 150.0).abs() < 1e-9);
    assert!((at(&keys, 1.5) - 225.0).abs() < 1e-9);
    for k in &mut keys {
        k.muted = true;
    }
    assert!(evaluate(&keys, s(0.5), false).is_none());
}

#[test]
fn muted_key_automation_uses_the_active_neighbours() {
    let mut keys = vec![
        Keyframe::new(s(0.0), Value::Vec2([0.0, 0.0])),
        Keyframe::new(s(1.0), Value::Vec2([50.0, 100.0])),
        Keyframe::new(s(2.0), Value::Vec2([100.0, 0.0])),
    ];
    for k in &mut keys {
        k.auto_bezier = true;
        k.in_interp = Interp::Bezier;
        k.out_interp = Interp::Bezier;
    }
    let all = keys.clone();
    let mut active = keys.clone();
    active.remove(1);
    keys[1].muted = true;
    for t in [0.0, 0.25, 0.5, 1.0, 1.5, 1.75, 2.0] {
        assert_eq!(evaluate(&keys, s(t), true), evaluate(&active, s(t), true), "{t}");
    }
    // The muted auto-Bezier key no longer bulges the motion path.
    assert_ne!(evaluate(&keys, s(0.5), true), evaluate(&all, s(0.5), true));
}

#[test]
fn mute_round_trips_and_survives_value_replacement() {
    let mut k = Keyframe::new(s(0.0), Value::Scalar(1.0));
    let json = serde_json::to_value(&k).unwrap();
    assert!(json.get("muted").is_none(), "false is the default and is skipped");
    k.muted = true;
    let json = serde_json::to_value(&k).unwrap();
    assert_eq!(json["muted"], serde_json::json!(true));
    let back: Keyframe = serde_json::from_value(json).unwrap();
    assert!(back.muted);
    let mut keys = vec![k];
    set_key(&mut keys, Keyframe::new(s(0.0), Value::Scalar(2.0)));
    assert!(keys[0].muted);
    assert_eq!(keys[0].value, Value::Scalar(2.0));
}

#[test]
fn feather_after_insert_survives_extreme_segment_index() {
    let mut p = ShapePath::polygon(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]], true);
    let point = |segment| FeatherPoint { segment, t: 0.9, radius: 1.0, tension: 0.0 };
    // A vertex inserted before the point moves it one segment on, stopping at usize::MAX.
    for segment in [usize::MAX, usize::MAX - 1] {
        p.feather = vec![point(segment)];
        p.feather_after_insert(0, None);
        assert_eq!(p.feather[0].segment, usize::MAX);
        assert_eq!(p.feather[0].t, 0.9);
    }
    // Splitting the point's own segment at t = 0.5 moves a point at t = 0.9 into the second half.
    p.feather = vec![point(usize::MAX - 1)];
    p.feather_after_insert(usize::MAX, Some(0.5));
    assert_eq!(p.feather[0].segment, usize::MAX);
    assert!((p.feather[0].t - 0.8).abs() < 1e-12, "t = {}", p.feather[0].t);
}

/// The position segment 0 → 1 through the arc-length table, whatever shortcut `segment_value` takes.
fn table_position(keys: &[Keyframe], x: f64) -> [f64; 3] {
    let (p0, p3) = (v3(&keys[0].value), v3(&keys[1].value));
    let (_, out_t) = tangents_of(keys, 0);
    let (in_t, _) = tangents_of(keys, 1);
    let seg = SpatialSeg::new([p0, [p0[0] + out_t[0], p0[1] + out_t[1], p0[2] + out_t[2]], [p3[0] + in_t[0], p3[1] + in_t[1], p3[2] + in_t[2]], p3]);
    seg.at_length(x * seg.length())
}

/// Arc-length tables built while `f` runs.
fn tables_built_by(f: impl FnOnce()) -> usize {
    let before = TABLES_BUILT.with(std::cell::Cell::get);
    f();
    TABLES_BUILT.with(std::cell::Cell::get) - before
}

#[test]
fn straight_linear_position_skips_the_arc_table_and_matches_it() {
    let (a, b) = ([3.0, 5.0, 0.0], [123.0, 45.0, -9.0]);
    let two_keys = vec![Keyframe::new(s(0.0), Value::Vec3(a)), Keyframe::new(s(1.0), Value::Vec3(b))];
    // Three collinear auto-Bezier keys: the first segment has non-zero handles that lie on its chord.
    let line = vec![Keyframe::new(s(0.0), Value::Vec3(a)), Keyframe::new(s(1.0), Value::Vec3(b)), Keyframe::new(s(2.0), Value::Vec3([243.0, 85.0, -18.0]))];
    for keys in [&two_keys, &line] {
        let times: Vec<f64> = (1..=9).map(|i| i as f64 / 10.0).collect();
        let mut got = vec![];
        let built = tables_built_by(|| got = times.iter().map(|&t| evaluate(keys, s(t), true).unwrap().as_vec3()).collect());
        assert_eq!(built, 0, "a straight linear segment needs no arc-length table");
        for (&t, p) in times.iter().zip(&got) {
            let chord = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
            let table = table_position(keys, t);
            for k in 0..3 {
                assert!((p[k] - chord[k]).abs() < 1e-9, "t={t} {p:?} vs chord {chord:?}");
                assert!((p[k] - table[k]).abs() < 1e-6, "t={t} {p:?} vs table {table:?}");
            }
        }
    }
    assert!(tables_built_by(|| _ = table_position(&two_keys, 0.5)) == 1, "the helper really builds a table");
}

#[test]
fn eased_straight_position_still_follows_the_arc_length_table() {
    let (a, b) = ([0.0, 0.0, 0.0], [100.0, 0.0, 0.0]);
    let keys = vec![Keyframe::new(s(0.0), Value::Vec3(a)).eased(), Keyframe::new(s(1.0), Value::Vec3(b)).eased()];
    let mut p = [0.0; 3];
    let built = tables_built_by(|| p = evaluate(&keys, s(0.25), true).unwrap().as_vec3());
    assert_eq!(built, 1);
    // Easy Ease is slow at the start: a quarter of the time covers well under a quarter of the line.
    assert!(p[0] > 0.0 && p[0] < 20.0 && p[1] == 0.0 && p[2] == 0.0, "{p:?}");
}

#[test]
fn curved_linear_position_is_unchanged_by_the_straight_shortcut() {
    let mut a = Keyframe::new(s(0.0), Value::Vec2([0.0, 0.0]));
    let mut b = Keyframe::new(s(2.0), Value::Vec2([400.0, 0.0]));
    a.spatial_auto = false;
    b.spatial_auto = false;
    a.spatial_out = [50.0, -300.0, 0.0];
    b.spatial_in = [80.0, 250.0, 0.0];
    let keys = vec![a, b];
    for (n, t) in [0.2, 0.5, 1.0, 1.7].into_iter().enumerate() {
        let mut p = [0.0; 3];
        // The first sample builds the segment's table, the next ones in the same segment reuse it.
        let built = tables_built_by(|| p = evaluate(&keys, s(t), true).unwrap().as_vec3());
        assert_eq!(built, usize::from(n == 0), "t={t}");
        let want = table_position(&keys, t / 2.0);
        assert!((p[0] - want[0]).abs() < 1e-9 && (p[1] - want[1]).abs() < 1e-9, "t={t} {p:?} vs {want:?}");
    }
    assert!(evaluate(&keys, s(0.5), true).unwrap().as_vec2()[1].abs() > 1.0, "the path leaves the chord");
}

/// The numeric components of an evaluated value as bit patterns, so equal means the same floats.
fn bits(v: Option<Value>) -> Option<Vec<u64>> {
    v.map(|v| v.components().iter().map(|c| c.to_bits()).collect())
}

/// Evaluations on this thread that filtered out muted keys while `f` ran.
fn filtered_by(f: impl FnOnce()) -> usize {
    let before = FILTERED.with(std::cell::Cell::get);
    f();
    FILTERED.with(std::cell::Cell::get) - before
}

#[test]
fn muted_keys_away_from_the_sample_are_not_filtered_and_change_nothing() {
    // 40 keys a second apart; every third one an auto-Bezier key (its ease reads both neighbours), the rest
    // with auto spatial tangents. The values wander so the path is curved.
    let base: Vec<Keyframe> = (0..40)
        .map(|i| {
            let f = i as f64;
            let mut k = Keyframe::new(s(f), Value::Vec3([f * 13.0 % 50.0, (f * 7.0).sin() * 40.0, f * 3.0 % 17.0]));
            if i % 3 == 0 {
                k.in_interp = Interp::Bezier;
                k.out_interp = Interp::Bezier;
                k.auto_bezier = true;
            }
            k
        })
        .collect();
    let patterns: Vec<(&str, Vec<usize>)> = vec![
        ("none", vec![]),
        ("one", vec![30]),
        ("long run", (10..25).collect()),
        ("first", vec![0]),
        ("last", vec![39]),
        ("both ends", vec![0, 39]),
        ("around segment 5", vec![4, 7]),
        ("inside segment 5", vec![5]),
        ("every third", (0..40).step_by(3).collect()),
        ("all", (0..40).collect()),
    ];
    // Before the first key, on keys, between them, past the last.
    let times: Vec<f64> = (-4..=170).map(|i| i as f64 * 0.25).collect();
    for orientation in [false, true] {
        let eval = |keys: &[Keyframe], t: f64| if orientation { evaluate_orientation(keys, s(t)) } else { evaluate(keys, s(t), true) };
        for (name, muted) in &patterns {
            let mut keys = base.clone();
            for &i in muted {
                keys[i].muted = true;
            }
            // What evaluating only the unmuted keys gives, which is what muting means.
            let active: Vec<Keyframe> = keys.iter().filter(|k| !k.muted).cloned().collect();
            for &t in &times {
                assert_eq!(bits(eval(&keys, t)), bits(eval(&active, t)), "{name}, orientation {orientation}, t={t}");
            }
            assert_eq!(eval(&keys, 5.5).is_none(), muted.len() == 40, "{name}");
        }
        // An earlier active key keeps a tied time away from the first-key boundary.
        let mut twins = vec![
            Keyframe::new(s(0.0), Value::Vec3([0.0; 3])),
            Keyframe::new(s(1.0), Value::Vec3([10.0; 3])),
            Keyframe::new(s(1.0), Value::Vec3([20.0; 3])),
            Keyframe::new(s(2.0), Value::Vec3([30.0; 3])),
        ];
        assert_eq!(filtered_by(|| assert_eq!(bits(eval(&twins, 1.0)), bits(Some(Value::Vec3([20.0; 3]))))), 0, "orientation {orientation}");
        twins[0].muted = true;
        assert_eq!(bits(eval(&twins, 1.0)), bits(Some(Value::Vec3([10.0; 3]))), "orientation {orientation}");
        let mut end =
            vec![Keyframe::new(s(0.0), Value::Vec3([0.0; 3])), Keyframe::new(s(5.0), Value::Vec3([1.0; 3])), Keyframe::new(s(5.0), Value::Vec3([2.0; 3]))];
        assert_eq!(filtered_by(|| assert_eq!(bits(eval(&end, 5.0)), bits(Some(Value::Vec3([2.0; 3]))))), 0, "orientation {orientation}");
        end[0].muted = true;
        assert_eq!(bits(eval(&end, 5.0)), bits(Some(Value::Vec3([1.0; 3]))), "orientation {orientation}");
        // A muted run elsewhere costs no filtering; the segments it touches still do.
        let mut keys = base.clone();
        keys[10..25].iter_mut().for_each(|k| k.muted = true);
        assert_eq!(filtered_by(|| _ = eval(&keys, 5.5)), 0, "orientation {orientation}");
        assert_eq!(filtered_by(|| _ = eval(&keys, 30.5)), 0, "orientation {orientation}");
        assert_eq!(filtered_by(|| _ = eval(&keys, 8.5)), 1, "orientation {orientation}: a neighbour of the segment is muted");
        assert_eq!(filtered_by(|| _ = eval(&keys, 12.5)), 1, "orientation {orientation}");
        // A single key is not its own twin: past it there is nothing to filter.
        let one = vec![Keyframe::new(s(1.0), Value::Vec3([4.0; 3]))];
        assert_eq!(filtered_by(|| _ = eval(&one, 3.0)), 0, "orientation {orientation}: a single key");
    }
}

#[test]
fn samples_in_one_curved_segment_share_an_arc_table_with_identical_results() {
    let mut keys: Vec<Keyframe> =
        [[0.0, 0.0], [200.0, 120.0], [330.0, -60.0], [420.0, 80.0]].iter().enumerate().map(|(i, p)| Keyframe::new(s(i as f64), Value::Vec2(*p))).collect();
    keys[1].in_interp = Interp::Bezier;
    keys[1].out_interp = Interp::Bezier;
    keys[1].in_ease = vec![Ease { speed: 40.0, influence: 0.4 }];
    keys[1].out_ease = vec![Ease { speed: 90.0, influence: 0.6 }];
    // Along the first segment, into the second, back into the first.
    let times: Vec<f64> = (0..30).map(|i| i as f64 * 0.03).chain((0..10).map(|i| 1.1 + i as f64 * 0.05)).chain((0..5).map(|i| 0.2 + i as f64 * 0.1)).collect();
    // A new thread starts without a remembered table.
    let fresh = |t: f64| {
        let keys = keys.clone();
        std::thread::spawn(move || bits(evaluate(&keys, s(t), true))).join().unwrap()
    };
    let want: Vec<_> = times.iter().map(|&t| fresh(t)).collect();
    let mut got = vec![];
    let built = tables_built_by(|| got = times.iter().map(|&t| bits(evaluate(&keys, s(t), true))).collect());
    assert_eq!(got, want);
    assert_eq!(built, 3, "first segment, second segment, first segment again");
    // A speed reads the path just before and just after `t`: one segment, one table.
    let k = keys.clone();
    let built = std::thread::spawn(move || tables_built_by(|| _ = speed(&k, s(0.5), true))).join().unwrap();
    assert_eq!(built, 1);
}

#[test]
fn a_path_accepts_a_plain_shape_or_a_tagged_path_and_rejects_other_kinds() {
    let current = Value::Path(ShapePath::rect([0.0, 0.0], 10.0, 10.0));
    let next = ShapePath::ellipse([5.0, 5.0], 20.0, 8.0);

    assert_eq!(current.coerce_json(&serde_json::to_value(&next).unwrap()), Some(Value::Path(next.clone())));
    assert_eq!(current.coerce_json(&serde_json::to_value(Value::Path(next.clone())).unwrap()), Some(Value::Path(next)));
    for other in [Value::Scalar(3.0), Value::Vec2([1.0, 2.0]), Value::Bool(true), Value::Layer(Some(4))] {
        assert_eq!(current.coerce_json(&serde_json::to_value(&other).unwrap()), None, "{other:?}");
    }
    // An explicit tag of another kind wins over plain path fields in the same object.
    let mixed = serde_json::json!({"t": "Scalar", "v": 3, "vertices": [], "in_tangents": [], "out_tangents": [], "closed": false});
    assert_eq!(current.coerce_json(&mixed), None);
}

#[test]
fn text_and_layer_values_reject_tagged_values_of_another_kind() {
    let mut doc = TextDoc::default();
    doc.set_text("Hello");
    let text = Value::Text(Box::new(doc));
    let tagged = serde_json::to_value(&text).unwrap();

    let Some(Value::Text(back)) = text.coerce_json(&tagged) else { panic!("tagged Text is accepted") };
    assert_eq!(back.text, "Hello");
    assert_eq!(text.coerce_json(&serde_json::json!({"t": "Scalar", "v": 3})), None);
    let Some(Value::Text(plain)) = text.coerce_json(&serde_json::json!({"text": "Hi"})) else { panic!("a plain TextDoc object is accepted") };
    assert_eq!(plain.text, "Hi");

    let layer = Value::Layer(Some(2));
    assert_eq!(layer.coerce_json(&serde_json::json!({"t": "Layer", "v": 7})), Some(Value::Layer(Some(7))));
    assert_eq!(layer.coerce_json(&serde_json::json!(7)), Some(Value::Layer(Some(7))));
    assert_eq!(layer.coerce_json(&serde_json::json!(null)), Some(Value::Layer(None)));
    assert_eq!(layer.coerce_json(&serde_json::json!({"t": "Scalar", "v": 3})), None);
}

#[test]
fn path_lerp_uses_destination_closure_at_endpoint() {
    let points = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]];
    let open = Value::Path(ShapePath::polygon(&points, false));
    let closed = Value::Path(ShapePath::polygon(&points, true));

    for (from, to, start_segments, end_segments) in [(&open, &closed, 2, 3), (&closed, &open, 3, 2)] {
        let mid = from.lerp(to, 0.5);
        assert_eq!(mid.as_path().unwrap().segment_count(), start_segments);
        let end = from.lerp(to, 1.0);
        assert_eq!(end.as_path().unwrap().segment_count(), end_segments);
    }
}

#[test]
fn path_discrete_parts_wait_for_the_destination_key_when_eased_progress_overshoots() {
    let points = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]];
    let open = Value::Path(ShapePath::polygon(&points, false));
    let closed = Value::Path(ShapePath::polygon(&points, true));
    let shorter = Value::Path(ShapePath::polygon(&points[..2], false));
    for (from, to) in [(&open, &closed), (&closed, &open), (&open, &shorter)] {
        let mut a = Keyframe::new(s(0.0), from.clone());
        let mut b = Keyframe::new(s(1.0), to.clone());
        a.out_interp = Interp::Bezier;
        b.in_interp = Interp::Bezier;
        a.out_ease = vec![Ease { speed: 8.0, influence: 0.5 }];
        b.in_ease = vec![Ease { speed: 8.0, influence: 0.5 }];
        // Eased progress is 1.28125 at 0.296875 s (above 1) and 0.5 at 0.5 s.
        for time in [0.25, 0.296875, 0.4, 0.5] {
            let value = evaluate(&[a.clone(), b.clone()], s(time), false).unwrap();
            let (got, src) = (value.as_path().unwrap(), from.as_path().unwrap());
            assert_eq!((got.closed, got.len()), (src.closed, src.len()), "{time}");
        }
    }
    // Direct calls keep the endpoint behaviour.
    assert_eq!(open.lerp(&closed, 1.0).as_path().unwrap().segment_count(), 3);
}
