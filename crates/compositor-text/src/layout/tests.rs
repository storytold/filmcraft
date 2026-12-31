use super::*;

fn st(size: f32) -> TextStyle {
    TextStyle { size, ..Default::default() }
}

fn ids(text: &str, s: &TextStyle) -> Vec<u32> {
    layout_uncached(text, s, &ParagraphStyle::default()).glyphs.iter().map(|g| g.id).collect()
}

fn ot(f: impl FnOnce(&mut OpenType)) -> TextStyle {
    let mut s = st(100.0);
    f(&mut s.opentype);
    s
}

fn serif() -> TextStyle {
    TextStyle { family: "Noto Serif".into(), ..st(100.0) }
}

#[test]
fn bundled_faces_list_their_features() {
    let inter = fonts::face(fonts::resolve("Inter", "Regular").face).features();
    for t in ["ss01", "dlig", "frac", "tnum", "sups", "ordn"] {
        assert!(inter.iter().any(|f| f == t), "{t} in {inter:?}");
    }
    let serif = fonts::face(fonts::resolve("Noto Serif", "Regular").face).features();
    for t in ["smcp", "c2sc", "onum", "lnum"] {
        assert!(serif.iter().any(|f| f == t), "{t} in {serif:?}");
    }
}

#[test]
fn opentype_features_substitute_glyphs() {
    let plain = st(100.0);
    assert_ne!(ids("1234567890", &plain), ids("1234567890", &ot(|o| o.set_stylistic_set(1, true))), "ss01 alternate digits");
    assert_ne!(ids("1/2", &plain), ids("1/2", &ot(|o| o.fractions = true)), "frac");
    assert_ne!(ids("1a 2o No", &plain), ids("1a 2o No", &ot(|o| o.ordinals = true)), "ordn");
    let tab = measure("1111", &ot(|o| o.figure_width = effectcraft_keyframe::FigureWidth::Tabular));
    let prop = measure("1111", &ot(|o| o.figure_width = effectcraft_keyframe::FigureWidth::Proportional));
    assert!((tab - prop).abs() > 1.0, "tabular {tab} vs proportional {prop}");
    let old = TextStyle { opentype: OpenType { figure_style: effectcraft_keyframe::FigureStyle::OldStyle, ..Default::default() }, ..serif() };
    assert_ne!(ids("123", &serif()), ids("123", &old), "onum");
}

#[test]
fn true_small_caps_and_superscripts_with_faux_fallback() {
    // Noto Serif has smcp: lowercase letters take their own small-capital glyphs at full size.
    let sc = TextStyle { caps: Caps::Small, ..serif() };
    let l = layout_uncached("Ab", &sc, &ParagraphStyle::default());
    let upper_b = ids("B", &serif())[0];
    assert_ne!(l.glyphs[1].id, upper_b, "true small cap glyph, not a scaled capital");
    assert_eq!(l.glyphs[1].size, 100.0);
    // Inter has no smcp: a capital scaled down.
    let faux = layout_uncached("Ab", &TextStyle { caps: Caps::Small, ..st(100.0) }, &ParagraphStyle::default());
    assert_eq!(faux.glyphs[1].id, ids("B", &st(100.0))[0]);
    assert!((faux.glyphs[1].size - 78.0).abs() < 0.01);
    // All Small Caps: capitals become small capitals too (c2sc).
    let all = TextStyle { opentype: OpenType { all_small_caps: true, ..Default::default() }, ..serif() };
    let a = layout_uncached("AB", &all, &ParagraphStyle::default());
    assert_ne!(a.glyphs[0].id, ids("A", &serif())[0]);
    // Superscript: Inter's sups figures at full size on the baseline; letters it lacks are
    // synthesized (smaller and raised).
    let sup = TextStyle { script: Script::Super, ..st(100.0) };
    let s2 = layout_uncached("2", &sup, &ParagraphStyle::default());
    assert_ne!(s2.glyphs[0].id, ids("2", &st(100.0))[0]);
    assert_eq!(s2.glyphs[0].size, 100.0);
    assert_eq!(s2.glyphs[0].y, 0.0);
    let sq = layout_uncached("q", &sup, &ParagraphStyle::default());
    if !feature_substitutes(sq.glyphs[0].face, b"sups", 'q') {
        assert!(sq.glyphs[0].size < 60.0 && sq.glyphs[0].y < -20.0, "{:?}", sq.glyphs[0]);
    }
    let sub = layout_uncached("2", &TextStyle { script: Script::Sub, ..st(100.0) }, &ParagraphStyle::default());
    assert_ne!(sub.glyphs[0].id, s2.glyphs[0].id);
}

#[test]
fn tracking_adds_a_thousandth_em_between_clusters() {
    let base = st(100.0);
    let spaced = TextStyle { tracking: 100.0, ..base.clone() };
    let kern = measure("AVAVAV", &base);
    let tracked = measure("AVAVAV", &spaced);
    assert!((tracked - kern - 5.0 * 10.0).abs() < 0.5, "{tracked} {kern}");
    assert!((measure("A", &spaced) - measure("A", &base)).abs() < 0.01);
}

#[test]
fn tracking_keeps_the_rightmost_glyph_at_the_alignment_anchor() {
    let base = st(100.0);
    let spaced = TextStyle { tracking: 100.0, ..base.clone() };
    let p = ParagraphStyle { align: Align::Right, ..Default::default() };
    for text in ["AVAVAV", "אבגדה", "AV אבג"] {
        let plain = layout_uncached(text, &base, &p);
        let tracked = layout_uncached(text, &spaced, &p);
        let a = plain.glyphs.last().unwrap();
        let b = tracked.glyphs.last().unwrap();
        assert_eq!(a.cluster, b.cluster);
        assert!((a.x - b.x).abs() < 0.01, "{text}: {}", a.x - b.x);
    }
}

#[test]
fn terminal_tracking_does_not_move_to_a_different_bidi_style_run() {
    // The first Hebrew cluster is visually last, but the logical last cluster has no tracking.
    let text = "I אבג";
    let rightmost = "I ".len();
    let next = "I א".len();
    let base = st(100.0);
    let spaced = TextStyle { tracking: 300.0, ..base.clone() };
    let runs = |em: TextStyle| [(0..rightmost, base.clone()), (rightmost..next, em), (next..text.len(), base.clone())];
    let plain = layout_rich_uncached(text, &runs(base.clone()), &[ParagraphStyle::default()]);
    for every_line in [false, true] {
        let p = ParagraphStyle { width: Some(plain.lines[0].width + 2.0), every_line, ..Default::default() };
        let tracked = layout_rich_uncached(text, &runs(spaced.clone()), &[p]);
        assert_eq!(tracked.lines.len(), 1);
        assert_eq!(tracked.glyphs.last().unwrap().cluster, rightmost);
        for (a, b) in plain.glyphs.iter().zip(&tracked.glyphs) {
            assert_eq!(a.cluster, b.cluster);
            assert!((a.x - b.x).abs() < 0.01, "extra gap before cluster {}", b.cluster);
        }
    }
}

#[test]
fn bidi_tracking_with_a_separator_does_not_underestimate_the_wrapped_line() {
    let prefix = "I\tאבג";
    let text = "I\tאבג XXXXXXXXXX";
    let last = "I\tאב".len();
    let base = st(100.0);
    let spaced = TextStyle { tracking: 300.0, ..base.clone() };
    let prefix_runs = [(0..last, base.clone()), (last..prefix.len(), base.clone())];
    let plain = layout_rich_uncached(prefix, &prefix_runs, &[ParagraphStyle::default()]);
    let width = plain.lines[0].width + 15.0;
    let runs = [(0..last, base.clone()), (last..prefix.len(), spaced), (prefix.len()..text.len(), base)];
    let p = ParagraphStyle { width: Some(width), ..ParagraphStyle::default() };
    let tracked = layout_rich_uncached(text, &runs, &[p]);
    assert!(tracked.lines[0].width <= width + 0.01, "the first line can break before the wider RTL run");
}

#[test]
fn negative_rtl_tracking_does_not_wrap_the_earlier_ltr_line() {
    let ltr = "II II II II\t";
    let text = "II II II II\tאבג";
    let base = st(100.0);
    let narrow = TextStyle { tracking: -300.0, ..base.clone() };
    let width = measure("II II", &base) + 2.0;
    let runs = [(0..ltr.len(), base), (ltr.len()..text.len(), narrow)];
    let p = ParagraphStyle { width: Some(width), ..ParagraphStyle::default() };
    let tracked = layout_rich_uncached(text, &runs, &[p]);
    assert_eq!(text[tracked.lines[0].range.clone()].trim_end(), "II II");
}

#[test]
fn tracking_does_not_wrap_a_line_that_fits_without_a_trailing_step() {
    let spaced = TextStyle { tracking: 100.0, ..st(100.0) };
    let width = measure("II II", &spaced) + 2.0;
    for every_line in [false, true] {
        let p = ParagraphStyle { width: Some(width), align: Align::Right, every_line, ..Default::default() };
        let text = "II II II II";
        let result = layout_uncached(text, &spaced, &p);
        let lines: Vec<_> = result.lines.iter().map(|l| text[l.range.clone()].trim()).collect();
        assert_eq!(lines, ["II II", "II II"]);
    }
}

#[test]
fn point_text_alignment() {
    let l = layout("Hello", &st(50.0), &ParagraphStyle { align: Align::Center, ..Default::default() });
    let line = &l.lines[0];
    assert!((line.x + line.width / 2.0).abs() < 0.01);
    let r = layout("Hello", &st(50.0), &ParagraphStyle { align: Align::Right, ..Default::default() });
    assert!((r.lines[0].x + r.lines[0].width).abs() < 0.01);
    assert_eq!(l.glyphs.len(), 5);
    assert!(l.bounds[1] < -30.0 && l.bounds[3] > 5.0, "{:?}", l.bounds);
}

#[test]
fn wraps_area_text_and_justifies() {
    let p = ParagraphStyle { width: Some(300.0), align: Align::Justify, ..Default::default() };
    let l = layout("the quick brown fox jumps over the lazy dog again and again", &st(40.0), &p);
    assert!(l.lines.len() >= 3, "{}", l.lines.len());
    for line in &l.lines[..l.lines.len() - 1] {
        assert!((line.width - 300.0).abs() < 0.5, "justified to the box: {}", line.width);
    }
    // the lines tile the text
    assert_eq!(l.lines[0].range.start, 0);
    for w in l.lines.windows(2) {
        assert_eq!(w[0].range.end, w[1].range.start);
        assert!(w[1].baseline > w[0].baseline);
    }
    let left = layout("the quick brown fox jumps over the lazy dog", &st(40.0), &ParagraphStyle { width: Some(300.0), ..Default::default() });
    assert!(left.lines.iter().all(|l| l.width <= 300.0 + 0.01));
}

#[test]
fn newlines_make_paragraphs_and_leading_adds() {
    let l = layout("one\ntwo\n\nfour", &st(30.0), &ParagraphStyle::default());
    assert_eq!(l.lines.len(), 4);
    assert_eq!(l.lines[1].range, 4..7);
    assert_eq!(l.lines[2].range, 8..8);
    let gap = l.lines[1].baseline - l.lines[0].baseline;
    let l2 = layout("one\ntwo", &st(30.0), &ParagraphStyle { leading: 10.0, ..Default::default() });
    assert!((l2.lines[1].baseline - l2.lines[0].baseline - gap - 10.0).abs() < 1e-3);
}

#[test]
fn carets_and_hit_testing() {
    let l = layout("abc\nde", &st(40.0), &ParagraphStyle::default());
    let (x0, _, li0) = l.caret(0);
    let (x1, _, _) = l.caret(1);
    let (x3, _, _) = l.caret(3);
    assert!(x0.abs() < 1e-3 && x1 > x0 && x3 > x1);
    assert_eq!(li0, 0);
    let (_, b4, li4) = l.caret(4);
    assert_eq!(li4, 1);
    assert!(b4 > 0.0);
    assert_eq!(l.hit(x1 + 1.0, 0.0), 1);
    assert_eq!(l.hit(1000.0, b4), 6);
    let rects = l.selection_rects(1, 5);
    assert_eq!(rects.len(), 2);
}

#[test]
fn bidi_reorders_rtl_runs() {
    // Hebrew letters are laid out right-to-left: the first logical letter is rightmost.
    let l = layout("ab \u{5d0}\u{5d1}\u{5d2} cd", &st(40.0), &ParagraphStyle::default());
    let x_of = |byte: usize| l.glyphs.iter().find(|g| g.cluster == byte).map(|g| g.x).unwrap();
    let alef = "ab ".len();
    let gimel = alef + 4;
    assert!(x_of(alef) > x_of(gimel), "alef right of gimel");
    assert!(x_of(0) < x_of(gimel) && x_of(alef) < x_of("ab \u{5d0}\u{5d1}\u{5d2} ".len()));
}

#[test]
fn all_caps_baseline_shift_and_underline() {
    let s = st(50.0);
    let up = measure("HELLO", &s);
    let all = measure("hello", &TextStyle { caps: Caps::All, ..s.clone() });
    assert!((up - all).abs() < 0.01);
    let l = layout("Hi", &TextStyle { baseline_shift: 10.0, underline: true, ..s }, &ParagraphStyle::default());
    assert!((l.glyphs[0].y + 10.0).abs() < 1e-3);
    assert_eq!(l.underlines.len(), 1);
}

#[test]
fn indexed_caret_lookup_matches_a_linear_scan() {
    let l = layout("fi abc\n\nde fg hi", &st(40.0), &ParagraphStyle::default());
    for pos in 0..=l.lines.iter().map(|x| x.range.end).max().unwrap_or(0) + 2 {
        let li = l.lines.iter().enumerate().filter(|(_, x)| x.range.start <= pos).map(|(i, _)| i).next_back().unwrap_or(0);
        let line = &l.lines[li];
        let want = line.carets.iter().min_by_key(|(b, _)| b.abs_diff(pos)).map_or(line.x, |c| c.1);
        assert_eq!(l.caret(pos), (want, line.baseline, li), "pos {pos}");
    }
}

#[test]
fn ligature_caret_interpolates() {
    // Inter has an "fi"-like ligature only via calt in some versions; use "ffi" which most
    // fonts ligate. Whatever shaping does, every char boundary has a caret.
    let l = layout("office", &st(40.0), &ParagraphStyle::default());
    let stops: Vec<usize> = l.lines[0].carets.iter().map(|c| c.0).collect();
    assert_eq!(stops, vec![0, 1, 2, 3, 4, 5, 6]);
    let xs: Vec<f32> = l.lines[0].carets.iter().map(|c| c.1).collect();
    assert!(xs.windows(2).all(|w| w[1] >= w[0]), "{xs:?}");
}

#[test]
fn fallback_font_for_missing_glyphs() {
    // Inter lacks Devanagari/Hebrew; Noto Serif lacks Hebrew too → glyphs still produced (notdef)
    let l = layout("A\u{3b1}", &TextStyle { family: "Noto Serif".into(), ..st(40.0) }, &ParagraphStyle::default());
    assert_eq!(l.glyphs.len(), 2);
    assert!(l.glyphs.iter().all(|g| g.id != 0));
}

#[test]
fn empty_text_has_a_caret() {
    let l = layout("", &st(40.0), &ParagraphStyle::default());
    assert_eq!(l.lines.len(), 1);
    assert_eq!(l.caret(0).0, 0.0);
    assert!(l.bounds[3] > l.bounds[1]);
}

fn rich(text: &str, runs: &[(Range<usize>, TextStyle)], para: ParagraphStyle) -> Layout {
    layout_rich_uncached(text, runs, &[para])
}

#[test]
fn mixed_sizes_share_a_baseline_and_take_the_largest_leading() {
    let text = "small BIG\nnext";
    let runs = [(0..6, st(20.0)), (6..9, st(80.0)), (9..text.len(), st(20.0))];
    let l = rich(text, &runs, ParagraphStyle::default());
    assert_eq!(l.lines.len(), 2);
    let y0 = l.glyphs[0].y;
    assert!(l.glyphs[..9].iter().all(|g| (g.y - y0).abs() < 1e-3), "one baseline per line");
    assert!(l.glyphs[7].size > l.glyphs[0].size * 3.0);
    // Line 2's advance is its own leading (20 px text: 24 px); line 1 is as tall as the big run.
    assert!((l.lines[1].baseline - l.lines[0].baseline - 24.0).abs() < 1e-3, "{}", l.lines[1].baseline);
    assert!(l.lines[0].ascent > 60.0);
    // A big run on the second line pushes it down by its 120% leading.
    let text2 = "aa\nBB";
    let l2 = rich(text2, &[(0..3, st(20.0)), (3..5, st(80.0))], ParagraphStyle::default());
    assert!((l2.lines[1].baseline - 96.0).abs() < 1e-3);
    // Explicit leading wins over auto.
    let mut fixed = st(20.0);
    fixed.leading = Some(50.0);
    let l3 = rich("a\nb", &[(0..3, fixed)], ParagraphStyle::default());
    assert!((l3.lines[1].baseline - 50.0).abs() < 1e-3);
}

#[test]
fn super_subscript_tsume_and_kerning_metrics() {
    let base = st(100.0);
    let sup = TextStyle { script: Script::Super, ..base.clone() };
    let sub = TextStyle { script: Script::Sub, ..base.clone() };
    // A letter the font has no superior / inferior glyph for: synthesized.
    let inter = fonts::resolve("Inter", "Regular").face;
    let c = "qwkzvjxyQWK".chars().find(|&c| !feature_substitutes(inter, b"sups", c) && !feature_substitutes(inter, b"subs", c)).unwrap();
    let text: String = ['x', c, 'y', c].iter().collect();
    let l = rich(&text, &[(0..1, base.clone()), (1..2, sup), (2..3, base.clone()), (3..4, sub)], ParagraphStyle::default());
    let g = &l.glyphs;
    assert!((g[1].size - 58.3).abs() < 0.1);
    assert!((g[1].y - (g[0].y - 33.3)).abs() < 0.1, "superscript raised by a third of the size");
    assert!((g[3].y - (g[2].y + 33.3)).abs() < 0.1, "subscript lowered");
    // Tsume removes side bearings; full tsume is narrower than none.
    let w0 = measure("onion", &base);
    let w1 = measure("onion", &TextStyle { tsume: 1.0, ..base.clone() });
    assert!(w1 < w0 - 5.0, "{w1} vs {w0}");
    // Manual kerning: +100/1000 em before each of the 5 later characters of AVAVAV, metrics off.
    let nokern = measure("AVAVAV", &TextStyle { kerning: false, ..base.clone() });
    let manual = measure("AVAVAV", &TextStyle { manual_kern: Some(100.0), ..base.clone() });
    assert!((manual - nokern - 50.0).abs() < 0.5, "{manual} {nokern}");
    let optical = measure("AVAVAV", &TextStyle { optical: true, ..base.clone() });
    assert!(optical > 0.0 && (optical - nokern).abs() < 100.0);
    // Horizontal scale stretches advances.
    let wide = measure("onion", &TextStyle { h_scale: 2.0, ..base.clone() });
    assert!((wide - 2.0 * w0).abs() < 0.5);
    let l = layout("o", &TextStyle { h_scale: 2.0, v_scale: 0.5, ..base }, &ParagraphStyle::default());
    assert_eq!((l.glyphs[0].h_scale, l.glyphs[0].v_scale), (2.0, 0.5));
}

#[test]
fn indents_and_paragraph_spacing() {
    let s = st(20.0);
    let text = "first paragraph here\nsecond one";
    let p0 = ParagraphStyle { width: Some(400.0), indent_start: 30.0, indent_first: 15.0, space_after: 10.0, ..Default::default() };
    let p1 = ParagraphStyle { width: Some(400.0), indent_end: 50.0, align: Align::Right, space_before: 7.0, ..Default::default() };
    let l = layout_rich_uncached(text, &[(0..text.len(), s.clone())], &[p0.clone(), p1]);
    assert!((l.lines[0].x - 45.0).abs() < 1e-3, "left + first-line indent: {}", l.lines[0].x);
    assert!((l.lines[1].x + l.lines[1].width - 350.0).abs() < 0.5, "right indent: {}", l.lines[1].x + l.lines[1].width);
    assert!((l.lines[1].baseline - l.lines[0].baseline - (24.0 + 10.0 + 7.0)).abs() < 1e-3);
    assert_eq!((l.lines[0].para, l.lines[1].para), (0, 1));
    assert!(l.lines[0].para_end && l.lines[1].para_end);
    // Wrapped lines after the first don't get the first-line indent.
    let long = "word ".repeat(30);
    let l = layout_rich_uncached(&long, &[(0..long.len(), s.clone())], &[p0]);
    assert!(l.lines.len() > 2);
    assert!((l.lines[1].x - 30.0).abs() < 1e-3);
    assert!(l.lines.iter().all(|ln| ln.x + ln.width <= 400.0 + 0.5));
    assert!(!l.lines[0].para_end);
    // Point text: a right-aligned paragraph's end indent moves it left of the origin.
    let l = layout_rich_uncached("abc", &[(0..3, s)], &[ParagraphStyle { align: Align::Right, indent_end: 12.0, ..Default::default() }]);
    assert!((l.lines[0].x + l.lines[0].width + 12.0).abs() < 1e-3);
}

#[test]
fn justify_last_line_modes_and_every_line_composer() {
    let text = "the quick brown fox jumps over the lazy dog and keeps running far";
    let s = st(30.0);
    let p = |last: Align| ParagraphStyle { width: Some(320.0), align: Align::Justify, justify_last: last, ..Default::default() };
    let left = layout_rich_uncached(text, &[(0..text.len(), s.clone())], &[p(Align::Left)]);
    let n = left.lines.len();
    assert!(n >= 3);
    assert!((left.lines[0].width - 320.0).abs() < 0.5);
    assert!(left.lines[n - 1].width < 320.0 && left.lines[n - 1].x.abs() < 1e-3);
    let center = layout_rich_uncached(text, &[(0..text.len(), s.clone())], &[p(Align::Center)]);
    let lc = &center.lines[n - 1];
    assert!((lc.x - (320.0 - lc.width) / 2.0).abs() < 0.5);
    let right = layout_rich_uncached(text, &[(0..text.len(), s.clone())], &[p(Align::Right)]);
    let lr = &right.lines[n - 1];
    assert!((lr.x + lr.width - 320.0).abs() < 0.5);
    let all = layout_rich_uncached(text, &[(0..text.len(), s.clone())], &[p(Align::Justify)]);
    assert!((all.lines[n - 1].width - 320.0).abs() < 0.5, "justify all stretches the last line");
    // Every-line composer: never worse (summed squared slack) than greedy breaking.
    let slack = |l: &Layout| -> f32 { l.lines[..l.lines.len() - 1].iter().map(|ln| (320.0 - ln.width).powi(2)).sum() };
    let greedy = layout_rich_uncached(text, &[(0..text.len(), s.clone())], &[ParagraphStyle { width: Some(320.0), ..Default::default() }]);
    let every = layout_rich_uncached(text, &[(0..text.len(), s)], &[ParagraphStyle { width: Some(320.0), every_line: true, ..Default::default() }]);
    assert!(slack(&every) <= slack(&greedy) + 1e-3, "{} vs {}", slack(&every), slack(&greedy));
    assert!(every.lines.iter().all(|ln| ln.width <= 320.0 + 0.5));
}

#[test]
fn hanging_punctuation_overhangs_the_box() {
    let s = st(40.0);
    let text = "\"Hi.\"";
    let p = ParagraphStyle { width: Some(400.0), hanging: true, ..Default::default() };
    let l = layout_rich_uncached(text, &[(0..text.len(), s.clone())], &[p]);
    assert!(l.lines[0].x < -1.0, "opening quote hangs left: {}", l.lines[0].x);
    let r =
        layout_rich_uncached(text, &[(0..text.len(), s)], &[ParagraphStyle { width: Some(400.0), hanging: true, align: Align::Right, ..Default::default() }]);
    assert!(r.lines[0].x + r.lines[0].width > 401.0, "closing quote hangs right");
}

#[test]
fn oversized_layout_requests_are_bounded_without_caching() {
    let text = "a".repeat(MAX_LAYOUT_BYTES + 1);
    let layout = layout(&text, &TextStyle::default(), &ParagraphStyle::default());
    assert_eq!(layout.text_len, text.len());
    assert!(layout.lines.is_empty() && layout.glyphs.is_empty());
    assert!(layout_rich_uncached("ok", &[], &[]).lines.len() == 1);
}

#[test]
fn rtl_paragraph_carets_run_right_to_left() {
    let text = "\u{5d0}\u{5d1}\u{5d2}";
    let l = layout_rich_uncached(text, &[(0..text.len(), st(40.0))], &[ParagraphStyle { rtl: Some(true), ..Default::default() }]);
    let xs: Vec<f32> = l.lines[0].carets.iter().map(|c| c.1).collect();
    assert_eq!(xs.len(), 4);
    assert!(xs.windows(2).all(|w| w[1] < w[0]), "{xs:?}");
    // Hit testing returns the logical position nearest the point.
    assert_eq!(l.hit(xs[1] + 0.5, 0.0), 2);
    assert_eq!(l.hit(xs[0] + 50.0, 0.0), 0);
}

/// #1563: text set in a named instance (`Black`) is laid out at the instance's axis values,
/// as if they had been set as variations; axes set on the text itself keep their values.
#[test]
fn named_instance_sets_the_base_variations() {
    const FAMILY: &str = "EffectCraft Layout Instance Test";
    fonts::add_font_data(crate::sfnt::test_font::variable(FAMILY, &[("Light", 300.0, None), ("Black", 900.0, None)], true));
    let st =
        |style: &str, variations: Vec<(String, f32)>| TextStyle { family: FAMILY.into(), style: style.into(), size: 50.0, variations, ..Default::default() };
    let coords = |l: &Layout| l.glyphs.iter().map(|g| crate::variable::coords(g.variations).to_vec()).collect::<Vec<_>>();
    let black = layout_uncached("Hi", &st("Black", vec![]), &ParagraphStyle::default());
    assert!(!black.glyphs.is_empty());
    assert!(coords(&black).iter().all(|c| c == &[("wght".to_string(), 900.0)]), "{:?}", coords(&black));
    let set = layout_uncached("Hi", &st("Black", vec![("wght".into(), 500.0)]), &ParagraphStyle::default());
    assert!(coords(&set).iter().all(|c| c == &[("wght".to_string(), 500.0)]), "{:?}", coords(&set));
    // A static family keeps no variations.
    let inter = layout_uncached("Hi", &TextStyle::default(), &ParagraphStyle::default());
    assert!(inter.glyphs.iter().all(|g| g.variations == 0));
}

/// After Effects 2026 (case 818): box text's first baseline is the `d` height (in whole
/// thousandths of an em) below the box top, at the nominal size also for superscript, whose
/// glyphs are then raised. EffectCraft used the font ascent of the drawn size (plus the
/// superscript rise): 89.1 px instead of 69.5 for Times New Roman at 100 px, and the
/// superscript glyphs 15.8 px low.
#[test]
fn box_text_first_baseline_is_the_d_height_as_after_effects() {
    let boxed = ParagraphStyle { width: Some(600.0), ..Default::default() };
    // The rule on a bundled face (works everywhere).
    for (family, size) in [("Inter", 100.0f32), ("Noto Serif", 50.0)] {
        let s = TextStyle { family: family.into(), ..st(size) };
        let r = fonts::resolve(family, "Regular");
        let f = fonts::face(r.face);
        let d = crate::outline_units(r.face, f.glyph('d').unwrap()).unwrap();
        let em = (kurbo::Shape::bounding_box(&*d).y1 as f32 / f.units_per_em() * 1000.0).round() / 1000.0;
        let l = layout("Hxg", &s, &boxed);
        assert!((l.lines[0].baseline - em * size).abs() < 1e-3, "{family}: {} vs {}", l.lines[0].baseline, em * size);
        assert!(l.lines[0].baseline < l.lines[0].ascent, "{family}: below the full ascent");
    }
    // After Effects' numbers, where the real fonts are installed.
    for (family, ae_normal) in [("Times New Roman", 69.5008f32), ("Arial", 71.5988)] {
        let r = fonts::resolve(family, "Regular");
        if fonts::face(r.face).info.family != family {
            continue;
        }
        for (size, script, glyph_baseline) in
            [(100.0, Script::Normal, ae_normal), (50.0, Script::Normal, ae_normal / 2.0), (100.0, Script::Super, ae_normal - 100.0 * SCRIPT_OFFSET)]
        {
            let s = TextStyle { family: family.into(), script, ..st(size) };
            let l = layout("Hxg", &s, &boxed);
            let drawn = l.glyphs[0].y;
            assert!((drawn - glyph_baseline).abs() < 0.15, "{family} {size} {script:?}: {drawn} vs AE {glyph_baseline}");
        }
    }
}

/// CodeRabbit on #1875: a face whose `d` is very short (a symbol or icon font) would put the
/// first baseline almost at the box top; below 0.3 of the ascent the font ascent is used.
#[test]
fn a_short_d_falls_back_to_the_font_ascent() {
    // Latin faces: the `d` is about 0.7 em, the ascent about 0.9 em.
    let near = |v: Option<f32>, want: f32| v.is_some_and(|v| (v - want).abs() < 1e-3);
    assert!(near(plausible_first(0.7, 100.0, 90.0), 70.0));
    // A `d` a tenth of the ascent: not a lowercase ascender.
    assert_eq!(plausible_first(0.09, 100.0, 90.0), None);
    assert_eq!(plausible_first(0.26, 100.0, 90.0), None);
    assert!(near(plausible_first(0.28, 100.0, 90.0), 28.0));
    // Broken values stay rejected; an unusable ascent does not reject a sane `d`.
    for (em, px) in [(0.0, 100.0), (-0.5, 100.0), (f32::NAN, 100.0), (5.0, 100.0), (0.7, f32::INFINITY)] {
        assert_eq!(plausible_first(em, px, 90.0), None, "{em} {px}");
    }
    assert!(near(plausible_first(0.7, 100.0, f32::NAN), 70.0));
    // The bundled faces keep the `d` rule.
    for family in ["Inter", "Noto Serif"] {
        let r = fonts::resolve(family, "Regular");
        assert!(first_ascent(r.face, 100.0).is_some(), "{family}");
    }
}

/// After Effects 2026 (EXPORTER t6): with Justify All and the every-line composer, a box that
/// the other justifications break into lines of 6, 6 and 1 words breaks 4 / 4 / 4, so the
/// stretched last line is not a lone word; word positions then match AE to 1 px.
#[test]
fn justify_all_balances_the_lines_with_the_every_line_composer() {
    let text = "one two three four five six seven eight nine ten eleven twelve";
    let s = st(30.0);
    let words = |l: &Layout| -> Vec<usize> { l.lines.iter().map(|ln| text[ln.range.clone()].split_whitespace().count()).collect() };
    let p = |last: Align| ParagraphStyle { width: Some(450.0), align: Align::Justify, justify_last: last, every_line: true, ..Default::default() };
    let left = layout_rich_uncached(text, &[(0..text.len(), s.clone())], &[p(Align::Left)]);
    let all = layout_rich_uncached(text, &[(0..text.len(), s)], &[p(Align::Justify)]);
    let (wl, wa) = (words(&left), words(&all));
    assert!(wl.last().copied().unwrap_or(0) < *wl.first().unwrap_or(&0), "{wl:?}");
    let (lo, hi) = (wa.iter().min().copied().unwrap_or(0), wa.iter().max().copied().unwrap_or(0));
    assert!(hi - lo <= 1, "Justify All balances the lines: {wa:?} (left-justified: {wl:?})");
}

/// After Effects 2026 (EXPORTER read-back t7): right-to-left point text with any justified
/// code (justify last left / centre / right, justify all) sits flush right at its anchor, as
/// right-aligned text does.
#[test]
fn rtl_point_text_with_a_justified_paragraph_is_flush_at_its_start() {
    let text = "Right to left";
    let s = st(30.0);
    let at = |align: Align, last: Align| {
        let p = ParagraphStyle { align, justify_last: last, rtl: Some(true), ..Default::default() };
        let l = layout_rich_uncached(text, &[(0..text.len(), s.clone())], &[p]);
        (l.lines[0].x, l.lines[0].x + l.lines[0].width)
    };
    let right = at(Align::Right, Align::Left);
    for last in [Align::Left, Align::Center, Align::Right, Align::Justify] {
        let got = at(Align::Justify, last);
        assert!((got.0 - right.0).abs() < 1e-3 && (got.1 - right.1).abs() < 1e-3, "{last:?}: {got:?} vs right-aligned {right:?}");
    }
}

/// The same holds when the direction is unset and the text itself resolves right to left.
#[test]
fn detected_rtl_point_text_with_a_justified_paragraph_is_flush_at_its_start() {
    let text = "\u{5d0}\u{5d1}\u{5d2} \u{5d3}\u{5d4}";
    let s = st(30.0);
    let at = |align: Align| {
        let p = ParagraphStyle { align, justify_last: Align::Left, rtl: None, ..Default::default() };
        let l = layout_rich_uncached(text, &[(0..text.len(), s.clone())], &[p]);
        (l.lines[0].x, l.lines[0].x + l.lines[0].width)
    };
    let (right, got) = (at(Align::Right), at(Align::Justify));
    assert!((got.0 - right.0).abs() < 1e-3 && (got.1 - right.1).abs() < 1e-3, "{got:?} vs right-aligned {right:?}");
}

/// Indents follow the resolved direction too: detected right-to-left text puts its start
/// indent on the right, as an explicit right-to-left paragraph does.
#[test]
fn detected_rtl_text_takes_its_indents_on_the_rtl_sides() {
    let text = "\u{5d0}\u{5d1}\u{5d2} \u{5d3}\u{5d4}";
    let s = st(30.0);
    let at = |rtl: Option<bool>| {
        let p = ParagraphStyle { align: Align::Justify, justify_last: Align::Left, indent_start: 20.0, rtl, ..Default::default() };
        let l = layout_rich_uncached(text, &[(0..text.len(), s.clone())], &[p]);
        (l.lines[0].x, l.lines[0].x + l.lines[0].width)
    };
    let (explicit, detected) = (at(Some(true)), at(None));
    assert!((detected.0 - explicit.0).abs() < 1e-3 && (detected.1 - explicit.1).abs() < 1e-3, "{detected:?} vs {explicit:?}");
}

/// Only the first line's own runs decide whether box text starts at the font ascent: a
/// vertical run further down leaves a horizontal first line on its `d`-height baseline.
#[test]
fn a_later_vertical_run_keeps_the_first_line_baseline() {
    let text = "Top\nside";
    let horiz = st(40.0);
    let vert = TextStyle { vertical: true, ..horiz.clone() };
    let p = ParagraphStyle { width: Some(400.0), ..Default::default() };
    let plain = layout_rich_uncached(text, &[(0..text.len(), horiz.clone())], std::slice::from_ref(&p));
    let mixed = layout_rich_uncached(text, &[(0..4, horiz), (4..text.len(), vert)], &[p]);
    assert!((mixed.lines[0].baseline - plain.lines[0].baseline).abs() < 1e-3, "{} vs {}", mixed.lines[0].baseline, plain.lines[0].baseline);
}

/// `Item::glyphs_in` finds a cluster range by bisection when the clusters are ordered, and agrees
/// with a full scan for ascending, descending and unordered clusters.
#[test]
fn item_glyphs_in_matches_a_full_scan() {
    let glyph =
        |cluster| ShapedGlyph { face: 0, id: cluster as u32, cluster, adv: 1.0, pre: 0.0, dx: 0.0, dy: 0.0, size: 10.0, run: 0, rise: 0.0, tracking: None };
    let asc: Vec<usize> = vec![0, 0, 1, 3, 3, 3, 5, 8];
    let desc: Vec<usize> = asc.iter().rev().copied().collect();
    let mixed: Vec<usize> = vec![3, 0, 5, 1, 8, 3, 0, 3];
    for (clusters, order) in [(&asc, Some(true)), (&desc, Some(false)), (&mixed, None)] {
        let item = Item::new(0..9, false, clusters.iter().map(|&c| glyph(c)).collect());
        assert_eq!(item.cluster_order, order);
        for (a, b) in [(0, 9), (0, 1), (1, 4), (3, 4), (4, 9), (6, 8), (9, 9), (2, 3)] {
            let got: Vec<usize> = item.glyphs_in(&(a..b)).map(|g| g.cluster).collect();
            let want: Vec<usize> = clusters.iter().copied().filter(|c| (a..b).contains(c)).collect();
            assert_eq!(got, want, "{clusters:?} {a}..{b}");
        }
    }
}

#[test]
fn run_lookup_by_bisection_matches_the_scan() {
    let scan = |runs: &[(Range<usize>, TextStyle)], b: usize| {
        runs.iter().position(|(r, _)| b >= r.start && b < r.end).unwrap_or_else(|| runs.iter().rposition(|(r, _)| r.start <= b).unwrap_or(0))
    };
    let runs: Vec<(Range<usize>, TextStyle)> = (0..50).map(|i| (i * 3..i * 3 + 3, st(10.0))).collect();
    let gapped: Vec<(Range<usize>, TextStyle)> = (0..50).map(|i| (i * 4..i * 4 + 3, st(10.0))).collect();
    // Overlapping runs: the first run holding a byte wins, as in the scan.
    let overlapping: Vec<(Range<usize>, TextStyle)> = vec![(0..10, st(10.0)), (5..15, st(20.0)), (12..20, st(30.0))];
    assert!(runs_ordered(&runs) && runs_ordered(&gapped) && !runs_ordered(&overlapping));
    for b in 0..220 {
        assert_eq!(run_at(&runs, true, b), scan(&runs, b), "{b}");
        assert_eq!(run_at(&gapped, true, b), scan(&gapped, b), "{b}");
        assert_eq!(run_at(&overlapping, false, b), scan(&overlapping, b), "{b}");
    }
    assert_eq!(run_at(&overlapping, false, 6), 0);
    // A reversed range (20..0) among others is not ordered either, and takes the scan.
    #[allow(clippy::reversed_empty_ranges)]
    let reversed: Vec<(Range<usize>, TextStyle)> = vec![(0..10, st(10.0)), (20..0, st(20.0)), (5..15, st(30.0)), (15..20, st(40.0))];
    assert!(!runs_ordered(&reversed));
    for b in 0..30 {
        assert_eq!(run_at(&reversed, runs_ordered(&reversed), b), scan(&reversed, b), "{b}");
    }
    assert_eq!(run_at(&[], true, 5), 0);
}
