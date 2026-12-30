//! Source Text payloads of Premiere Pro text layers: the text itself, its character and
//! paragraph styling, per-character style ranges and the appearance settings Premiere stores in
//! the same JSON document.
//!
//! The payload is the layout a Premiere project stores in the `Source Text` parameter: a
//! little-endian `u64` byte count followed by UTF-16LE JSON, base64-encoded. The JSON uses
//! Premiere's `mTextParam` / `mStyleSheet` shape: style values are `{"mParamValues":[[position,
//! value], …]}` change lists over character offsets, which carry per-character ranges as well as
//! the base style. Style properties Premiere's Source Text document has no place for are written
//! alongside as extra fields (gradients, the second stroke, colour alpha and font style) so a
//! FilmCraft project round-trips exactly; Premiere ignores the extra fields.
//!
//! The writer and reader are clean-room: the format was derived from public format notes and
//! sample documents, not from Adobe code.

use base64::Engine as _;
use filmcraft_project::EffectInstance;
use filmcraft_project::effect::find_effect;
use filmcraft_project::graphic_design::{CharStyle, StyleRun, char_style_at};
use filmcraft_project::keyframe::{Param, ParamValue};
use filmcraft_time::Tick;
use serde_json::{Map, Value, json};

const TEXT_LAYER: &str = filmcraft_project::graphic::TEXT_LAYER;

/// Encode a text layer's Source Text payload (base64 of the length-prefixed UTF-16LE JSON).
pub(crate) fn source_text_payload(effect: &EffectInstance) -> String {
    encode_document(&source_text_json(effect))
}

/// Encode a Source Text JSON document as the base64 payload Premiere stores.
pub(crate) fn encode_document(value: &Value) -> String {
    let text = value.to_string();
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut body = Vec::with_capacity(units.len() * 2);
    for unit in units {
        body.extend_from_slice(&unit.to_le_bytes());
    }
    let mut bytes = Vec::with_capacity(body.len() + 8);
    bytes.extend_from_slice(&(body.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&body);
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Decode a base64 Source Text payload into its JSON document.
pub(crate) fn decode_document(encoded: &str) -> Option<Value> {
    if encoded.len() > 8 * 1024 * 1024 {
        return None;
    }
    let cleaned: String = encoded.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD.decode(cleaned).ok()?;
    let len = usize::try_from(u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?)).ok()?;
    let body = bytes.get(8..8usize.checked_add(len)?)?;
    if len % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = body.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    let json = String::from_utf16(&units).ok()?;
    serde_json::from_str(&json).ok()
}

fn num_json(v: f64) -> Value {
    if !v.is_finite() {
        return Value::Null;
    }
    serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number)
}

fn rgb_u32(c: [f32; 4]) -> u32 {
    let ch = |v: f32| (f64::from(v.clamp(0.0, 1.0)) * 255.0).round() as u32;
    (ch(c[0]) << 16) | (ch(c[1]) << 8) | ch(c[2])
}

fn color_from_rgb(rgb: u32, alpha: f32) -> [f32; 4] {
    [((rgb >> 16) & 0xff) as f32 / 255.0, ((rgb >> 8) & 0xff) as f32 / 255.0, (rgb & 0xff) as f32 / 255.0, alpha]
}

fn pv_single(value: Value) -> Value {
    json!({ "mParamValues": [[0, value]] })
}

/// A style property's `mParamValues` list: the base value at character 0, then every change at
/// the character where the per-character range starts or stops.
fn series(base: Value, n: usize, runs: &[StyleRun], pick: impl Fn(&CharStyle) -> Option<Value>) -> Value {
    let mut entries: Vec<(usize, Value)> = Vec::new();
    for i in 0..n.max(1) {
        let value = if i < n {
            let style = char_style_at(runs, i);
            pick(&style).unwrap_or_else(|| base.clone())
        } else {
            base.clone()
        };
        if entries.last().is_some_and(|(_, last)| *last == value) {
            continue;
        }
        entries.push((i, value));
    }
    json!({ "mParamValues": entries.iter().map(|(i, v)| json!([i, v])).collect::<Vec<Value>>() })
}

fn default_param(id: &str) -> ParamValue {
    find_effect(TEXT_LAYER).and_then(|d| d.param(id)).map(|p| p.default.clone()).unwrap_or(ParamValue::Float(0.0))
}

fn param_value(effect: &EffectInstance, id: &str) -> ParamValue {
    effect.params.get(id).map(|p| p.value_at(Tick::ZERO)).unwrap_or_else(|| default_param(id))
}

fn text_str(effect: &EffectInstance, id: &str) -> String {
    match param_value(effect, id) {
        ParamValue::Text(s) => s,
        _ => String::new(),
    }
}

fn text_f64(effect: &EffectInstance, id: &str, fallback: f64) -> f64 {
    param_value(effect, id).as_f64().filter(|v| v.is_finite()).unwrap_or(fallback)
}

fn text_bool(effect: &EffectInstance, id: &str) -> bool {
    param_value(effect, id).as_bool().unwrap_or(false)
}

fn text_u32(effect: &EffectInstance, id: &str) -> u32 {
    match param_value(effect, id) {
        ParamValue::Choice(v) => v,
        v => v.as_f64().filter(|v| v.is_finite() && *v >= 0.0).map_or(0, |v| v as u32),
    }
}

fn text_color(effect: &EffectInstance, id: &str) -> [f32; 4] {
    param_value(effect, id).as_color().unwrap_or([1.0, 1.0, 1.0, 1.0])
}

/// The Source Text JSON document of a `graphic_text` layer.
pub(crate) fn source_text_json(effect: &EffectInstance) -> Value {
    let text = text_str(effect, "text");
    let n = text.chars().count();
    let runs: &[StyleRun] = effect.layer.as_ref().map_or(&[], |l| &l.runs[..]);

    let font = text_str(effect, "font");
    let font_style = text_str(effect, "font_style");
    let size = text_f64(effect, "size", 100.0);
    let align = text_u32(effect, "align").min(3);
    let tracking = text_f64(effect, "tracking", 0.0);
    let kerning = text_bool(effect, "kerning");
    let ligatures = text_bool(effect, "ligatures");
    let leading = text_f64(effect, "leading", 0.0);
    let baseline_shift = text_f64(effect, "baseline_shift", 0.0);
    let faux_bold = text_bool(effect, "faux_bold");
    let faux_italic = text_bool(effect, "faux_italic");
    let caps = text_u32(effect, "caps").min(2);
    let underline = text_bool(effect, "underline");
    let strikethrough = text_bool(effect, "strikethrough");
    let box_width = text_f64(effect, "box_width", 0.0);
    let box_height = text_f64(effect, "box_height", 0.0);
    let vertical = text_bool(effect, "vertical");

    let fill = text_bool(effect, "fill");
    let fill_color = text_color(effect, "fill_color");
    let fill_kind = text_u32(effect, "fill_kind");
    let gradient_start = text_color(effect, "gradient_start");
    let gradient_end = text_color(effect, "gradient_end");
    let gradient_angle = text_f64(effect, "gradient_angle", 0.0);
    let gradient_offset = text_f64(effect, "gradient_offset", 0.0);

    let stroke = text_bool(effect, "stroke");
    let stroke_color = text_color(effect, "stroke_color");
    let stroke_width = text_f64(effect, "stroke_width", 4.0);
    let stroke_type = text_u32(effect, "stroke_type").min(2);
    let stroke2 = text_bool(effect, "stroke2");
    let stroke2_color = text_color(effect, "stroke2_color");
    let stroke2_width = text_f64(effect, "stroke2_width", 10.0);
    let stroke2_type = text_u32(effect, "stroke2_type").min(2);

    let background = text_bool(effect, "background");
    let background_color = text_color(effect, "background_color");
    let background_opacity = text_f64(effect, "background_opacity", 75.0);
    let background_size = text_f64(effect, "background_size", 12.0);
    let background_radius = text_f64(effect, "background_radius", 0.0);

    let shadow = text_bool(effect, "shadow");
    let shadow_color = text_color(effect, "shadow_color");
    let shadow_opacity = text_f64(effect, "shadow_opacity", 75.0);
    let shadow_angle = text_f64(effect, "shadow_angle", 135.0);
    let shadow_distance = text_f64(effect, "shadow_distance", 10.0);
    let shadow_size = text_f64(effect, "shadow_size", 0.0);
    let shadow_blur = text_f64(effect, "shadow_blur", 40.0);

    let mut sheet = Map::new();
    sheet.insert("mBaselineOption".into(), pv_single(json!(0)));
    sheet.insert("mBaselineShift".into(), series(num_json(baseline_shift), n, runs, |s| s.baseline_shift.map(|v| num_json(f64::from(v)))));
    sheet.insert("mCapsOption".into(), series(Value::from(caps), n, runs, |s| s.caps.map(Value::from)));
    sheet.insert("mFauxBold".into(), series(Value::Bool(faux_bold), n, runs, |s| s.faux_bold.map(Value::Bool)));
    sheet.insert("mFauxItalic".into(), series(Value::Bool(faux_italic), n, runs, |s| s.faux_italic.map(Value::Bool)));
    sheet.insert("mFillColor".into(), series(Value::from(rgb_u32(fill_color)), n, runs, |s| s.fill.map(|c| Value::from(rgb_u32(c)))));
    sheet.insert("mFillAlpha".into(), series(num_json(f64::from(fill_color[3])), n, runs, |s| s.fill.map(|c| num_json(f64::from(c[3])))));
    sheet.insert("mFillVisible".into(), pv_single(Value::Bool(fill)));
    sheet.insert("mFillOverStroke".into(), pv_single(Value::Bool(true)));
    sheet.insert("mFontName".into(), series(Value::String(font.clone()), n, runs, |s| s.font.clone().map(Value::String)));
    sheet.insert("mFontStyle".into(), series(Value::String(font_style.clone()), n, runs, |s| s.font_style.clone().map(Value::String)));
    sheet.insert("mFontSize".into(), series(num_json(size), n, runs, |s| s.size.map(|v| num_json(f64::from(v)))));
    sheet.insert("mKerning".into(), pv_single(json!(i32::from(kerning))));
    sheet.insert("mStrokeColor".into(), series(Value::from(rgb_u32(stroke_color)), n, runs, |s| s.stroke_color.map(|c| Value::from(rgb_u32(c)))));
    sheet.insert("mStrokeAlpha".into(), series(num_json(f64::from(stroke_color[3])), n, runs, |s| s.stroke_color.map(|c| num_json(f64::from(c[3])))));
    sheet.insert("mStrokeVisible".into(), series(Value::Bool(stroke), n, runs, |s| s.stroke.map(Value::Bool)));
    sheet.insert("mStrokeWidth".into(), series(num_json(stroke_width), n, runs, |s| s.stroke_width.map(|v| num_json(f64::from(v)))));
    sheet.insert("mStrokeType".into(), series(Value::from(stroke_type), n, runs, |s| s.stroke_type.map(Value::from)));
    sheet.insert("mStroke2Color".into(), series(Value::from(rgb_u32(stroke2_color)), n, runs, |s| s.stroke2_color.map(|c| Value::from(rgb_u32(c)))));
    sheet.insert("mStroke2Alpha".into(), series(num_json(f64::from(stroke2_color[3])), n, runs, |s| s.stroke2_color.map(|c| num_json(f64::from(c[3])))));
    sheet.insert("mStroke2Visible".into(), series(Value::Bool(stroke2), n, runs, |s| s.stroke2.map(Value::Bool)));
    sheet.insert("mStroke2Width".into(), series(num_json(stroke2_width), n, runs, |s| s.stroke2_width.map(|v| num_json(f64::from(v)))));
    sheet.insert("mStroke2Type".into(), series(Value::from(stroke2_type), n, runs, |s| s.stroke2_type.map(Value::from)));
    sheet.insert("mStrikethrough".into(), series(Value::Bool(strikethrough), n, runs, |s| s.strikethrough.map(Value::Bool)));
    sheet.insert("mText".into(), Value::String(text));
    sheet.insert("mTracking".into(), series(num_json(tracking), n, runs, |s| s.tracking.map(|v| num_json(f64::from(v)))));
    sheet.insert("mTsumi".into(), pv_single(json!(0)));
    sheet.insert("mUnderline".into(), series(Value::Bool(underline), n, runs, |s| s.underline.map(Value::Bool)));

    // FilmCraft extensions: fields Premiere's Source Text document has no standard place for.
    // The base style is kept because the standard change lists start at character 0, which may
    // already carry a per-character override; without it the layer's own style could not be
    // told apart from its first run.
    sheet.insert(
        "mBaseValues".into(),
        json!({
            "mBaselineShift": num_json(baseline_shift),
            "mCapsOption": caps,
            "mFauxBold": faux_bold,
            "mFauxItalic": faux_italic,
            "mFillAlpha": num_json(f64::from(fill_color[3])),
            "mFillColor": rgb_u32(fill_color),
            "mFontName": font,
            "mFontSize": num_json(size),
            "mFontStyle": font_style,
            "mStroke2Alpha": num_json(f64::from(stroke2_color[3])),
            "mStroke2Color": rgb_u32(stroke2_color),
            "mStroke2Type": stroke2_type,
            "mStroke2Visible": stroke2,
            "mStroke2Width": num_json(stroke2_width),
            "mStrokeAlpha": num_json(f64::from(stroke_color[3])),
            "mStrokeColor": rgb_u32(stroke_color),
            "mStrokeType": stroke_type,
            "mStrokeVisible": stroke,
            "mStrokeWidth": num_json(stroke_width),
            "mStrikethrough": strikethrough,
            "mTracking": num_json(tracking),
            "mUnderline": underline,
        }),
    );
    sheet.insert("mGradientVisible".into(), Value::Bool(fill_kind == 1));
    sheet.insert("mGradientStart".into(), Value::from(rgb_u32(gradient_start)));
    sheet.insert("mGradientStartAlpha".into(), num_json(f64::from(gradient_start[3])));
    sheet.insert("mGradientEnd".into(), Value::from(rgb_u32(gradient_end)));
    sheet.insert("mGradientEndAlpha".into(), num_json(f64::from(gradient_end[3])));
    sheet.insert("mGradientAngle".into(), num_json(gradient_angle));
    sheet.insert("mGradientOffset".into(), num_json(gradient_offset));

    let text_param = json!({
        "mAlignment": align,
        "mBackFillAlpha": num_json(f64::from(background_color[3])),
        "mBackFillColor": rgb_u32(background_color),
        "mBackFillCornerRadius": num_json(background_radius),
        "mBackFillOpacity": num_json(background_opacity),
        "mBackFillSize": num_json(background_size),
        "mBackFillVisible": background,
        "mDefaultRun": [],
        "mHeight": num_json(box_height),
        "mHindiDigits": false,
        "mIndic": false,
        "mIsVerticalText": vertical,
        "mLeading": num_json(leading),
        "mLigatures": ligatures,
        "mRTL": false,
        "mShadowAlpha": num_json(f64::from(shadow_color[3])),
        "mShadowAngle": num_json(shadow_angle),
        "mShadowBlur": num_json(shadow_blur),
        "mShadowColor": rgb_u32(shadow_color),
        "mShadowOpacity": num_json(shadow_opacity),
        "mShadowOffset": num_json(shadow_distance),
        "mShadowSize": num_json(shadow_size),
        "mShadowVisible": shadow,
        "mStyleSheet": Value::Object(sheet),
        "mTabWidth": 400,
        "mVersion": 1,
        "mWidth": num_json(box_width),
    });
    json!({ "mTextParam": text_param })
}

fn entries_of(v: &Value) -> Option<Vec<(usize, Value)>> {
    let arr = v.get("mParamValues")?.as_array()?;
    let mut out = Vec::new();
    for entry in arr {
        let pair = entry.as_array()?;
        let pos = pair.first()?.as_f64()?;
        let value = pair.get(1)?;
        if pos.is_finite() && pos >= 0.0 {
            out.push((pos as usize, value.clone()));
        }
    }
    if out.is_empty() {
        return None;
    }
    out.sort_by_key(|(pos, _)| *pos);
    Some(out)
}

fn style_entries(v: &Value) -> Vec<(usize, Value)> {
    entries_of(v).unwrap_or_else(|| vec![(0, v.clone())])
}

fn first_value(v: &Value) -> Value {
    let entries = style_entries(v);
    entries.iter().find(|(pos, _)| *pos == 0).or_else(|| entries.first()).map(|(_, value)| value.clone()).unwrap_or(Value::Null)
}

fn value_at(series: &[(usize, Value)], index: usize) -> &Value {
    let mut current = &series[0].1;
    for (pos, value) in series {
        if *pos <= index {
            current = value;
        } else {
            break;
        }
    }
    current
}

fn value_str(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

fn value_f64(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok())).filter(|x| x.is_finite())
}

fn value_bool(v: &Value) -> Option<bool> {
    if let Some(b) = v.as_bool() {
        Some(b)
    } else if let Some(n) = v.as_f64() {
        Some(n != 0.0)
    } else {
        v.as_str().map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
    }
}

fn value_u32(v: &Value) -> Option<u32> {
    value_f64(v).filter(|n| *n >= 0.0).map(|n| n as u32)
}

fn value_rgb(v: &Value) -> Option<u32> {
    let n = v.as_u64().or_else(|| value_f64(v).filter(|n| *n >= 0.0).map(|n| n as u64))?;
    Some((n & 0x00ff_ffff) as u32)
}

fn value_alpha(v: &Value) -> Option<f32> {
    value_f64(v).map(|a| a.clamp(0.0, 1.0) as f32)
}

fn put_text(effect: &mut EffectInstance, id: &str, value: Option<String>) {
    if let Some(value) = value {
        effect.params.insert(id.into(), Param::new(ParamValue::Text(value)));
    }
}

fn put_float(effect: &mut EffectInstance, id: &str, value: Option<f64>) {
    if let Some(value) = value.filter(|v| v.is_finite()) {
        effect.params.insert(id.into(), Param::new(ParamValue::Float(value)));
    }
}

fn put_bool(effect: &mut EffectInstance, id: &str, value: Option<bool>) {
    if let Some(value) = value {
        effect.params.insert(id.into(), Param::new(ParamValue::Bool(value)));
    }
}

fn put_choice(effect: &mut EffectInstance, id: &str, value: Option<u32>, max: u32) {
    if let Some(value) = value {
        effect.params.insert(id.into(), Param::new(ParamValue::Choice(value.min(max))));
    }
}

fn put_color(effect: &mut EffectInstance, id: &str, rgb: Option<Value>, alpha: Option<Value>, fallback_alpha: f32) {
    if let Some(rgb) = rgb.and_then(|v| value_rgb(&v)) {
        let a = alpha.and_then(|v| value_alpha(&v)).unwrap_or(fallback_alpha);
        effect.params.insert(id.into(), Param::new(ParamValue::Color(color_from_rgb(rgb, a))));
    }
}

fn apply_source_style(effect: &mut EffectInstance, sheet: &Map<String, Value>, text_param: &Map<String, Value>) {
    let base_values = sheet.get("mBaseValues").and_then(Value::as_object);
    let get_sheet = |key: &str| base_values.and_then(|base| base.get(key)).cloned().or_else(|| sheet.get(key).map(first_value));
    let get_top = |key: &str| text_param.get(key).map(first_value);

    let text = get_sheet("mText").and_then(|v| value_str(&v)).or_else(|| get_top("mText").and_then(|v| value_str(&v)));
    put_text(effect, "text", text);
    put_text(effect, "font", get_sheet("mFontName").and_then(|v| value_str(&v)));
    put_text(effect, "font_style", get_sheet("mFontStyle").and_then(|v| value_str(&v)));

    put_float(effect, "size", get_sheet("mFontSize").and_then(|v| value_f64(&v)));
    put_choice(effect, "align", get_top("mAlignment").and_then(|v| value_u32(&v)), 3);
    put_float(effect, "tracking", get_sheet("mTracking").and_then(|v| value_f64(&v)));
    put_bool(effect, "kerning", get_sheet("mKerning").and_then(|v| value_bool(&v)));
    put_bool(effect, "ligatures", get_top("mLigatures").and_then(|v| value_bool(&v)));
    put_float(effect, "leading", get_top("mLeading").and_then(|v| value_f64(&v)));
    put_float(effect, "baseline_shift", get_sheet("mBaselineShift").and_then(|v| value_f64(&v)));
    put_bool(effect, "faux_bold", get_sheet("mFauxBold").and_then(|v| value_bool(&v)));
    put_bool(effect, "faux_italic", get_sheet("mFauxItalic").and_then(|v| value_bool(&v)));
    put_choice(effect, "caps", get_sheet("mCapsOption").and_then(|v| value_u32(&v)), 2);
    put_bool(effect, "underline", get_sheet("mUnderline").and_then(|v| value_bool(&v)));
    put_bool(effect, "strikethrough", get_sheet("mStrikethrough").and_then(|v| value_bool(&v)));
    put_float(effect, "box_width", get_top("mWidth").and_then(|v| value_f64(&v)));
    put_float(effect, "box_height", get_top("mHeight").and_then(|v| value_f64(&v)));
    put_bool(effect, "vertical", get_top("mIsVerticalText").and_then(|v| value_bool(&v)));

    put_bool(effect, "fill", get_sheet("mFillVisible").and_then(|v| value_bool(&v)));
    put_color(effect, "fill_color", get_sheet("mFillColor"), get_sheet("mFillAlpha"), 1.0);
    if let Some(kind) = get_sheet("mGradientVisible").and_then(|v| value_bool(&v)) {
        put_choice(effect, "fill_kind", Some(u32::from(kind)), 1);
    }
    put_color(effect, "gradient_start", get_sheet("mGradientStart"), get_sheet("mGradientStartAlpha"), 1.0);
    put_color(effect, "gradient_end", get_sheet("mGradientEnd"), get_sheet("mGradientEndAlpha"), 1.0);
    put_float(effect, "gradient_angle", get_sheet("mGradientAngle").and_then(|v| value_f64(&v)));
    put_float(effect, "gradient_offset", get_sheet("mGradientOffset").and_then(|v| value_f64(&v)));

    put_bool(effect, "stroke", get_sheet("mStrokeVisible").and_then(|v| value_bool(&v)));
    put_color(effect, "stroke_color", get_sheet("mStrokeColor"), get_sheet("mStrokeAlpha"), 1.0);
    put_float(effect, "stroke_width", get_sheet("mStrokeWidth").and_then(|v| value_f64(&v)));
    put_choice(effect, "stroke_type", get_sheet("mStrokeType").and_then(|v| value_u32(&v)), 2);
    put_bool(effect, "stroke2", get_sheet("mStroke2Visible").and_then(|v| value_bool(&v)));
    put_color(effect, "stroke2_color", get_sheet("mStroke2Color"), get_sheet("mStroke2Alpha"), 1.0);
    put_float(effect, "stroke2_width", get_sheet("mStroke2Width").and_then(|v| value_f64(&v)));
    put_choice(effect, "stroke2_type", get_sheet("mStroke2Type").and_then(|v| value_u32(&v)), 2);

    put_bool(effect, "background", get_top("mBackFillVisible").and_then(|v| value_bool(&v)));
    put_color(effect, "background_color", get_top("mBackFillColor"), get_top("mBackFillAlpha"), 1.0);
    put_float(effect, "background_opacity", get_top("mBackFillOpacity").and_then(|v| value_f64(&v)));
    put_float(effect, "background_size", get_top("mBackFillSize").and_then(|v| value_f64(&v)));
    put_float(effect, "background_radius", get_top("mBackFillCornerRadius").and_then(|v| value_f64(&v)));

    put_bool(effect, "shadow", get_top("mShadowVisible").and_then(|v| value_bool(&v)));
    put_color(effect, "shadow_color", get_top("mShadowColor"), get_top("mShadowAlpha"), 1.0);
    put_float(effect, "shadow_opacity", get_top("mShadowOpacity").and_then(|v| value_f64(&v)));
    put_float(effect, "shadow_angle", get_top("mShadowAngle").and_then(|v| value_f64(&v)));
    put_float(effect, "shadow_distance", get_top("mShadowOffset").or_else(|| get_top("mShadowDistance")).and_then(|v| value_f64(&v)));
    put_float(effect, "shadow_size", get_top("mShadowSize").and_then(|v| value_f64(&v)));
    put_float(effect, "shadow_blur", get_top("mShadowBlur").and_then(|v| value_f64(&v)));

    apply_character_runs(effect, sheet);
}

struct RunBuilder {
    per_char: Vec<CharStyle>,
    changed: bool,
}

impl RunBuilder {
    fn series<T: PartialEq + Clone>(
        &mut self,
        sheet: &Map<String, Value>,
        key: &str,
        base: T,
        extract: impl Fn(&Value) -> Option<T>,
        mut assign: impl FnMut(&mut CharStyle, T),
    ) {
        let Some(series) = sheet.get(key).map(style_entries) else { return };
        for (i, style) in self.per_char.iter_mut().enumerate() {
            if let Some(v) = extract(value_at(&series, i))
                && v != base
            {
                assign(style, v);
                self.changed = true;
            }
        }
    }

    fn color(&mut self, sheet: &Map<String, Value>, key: &str, alpha_key: &str, base: [f32; 4], mut assign: impl FnMut(&mut CharStyle, [f32; 4])) {
        let Some(series) = sheet.get(key).map(style_entries) else { return };
        let alpha_series = sheet.get(alpha_key).map(style_entries);
        for (i, style) in self.per_char.iter_mut().enumerate() {
            let Some(rgb) = value_rgb(value_at(&series, i)) else { continue };
            let a = alpha_series.as_ref().and_then(|a| value_alpha(value_at(a, i))).unwrap_or(base[3]);
            let color = color_from_rgb(rgb, a);
            if color != base {
                assign(style, color);
                self.changed = true;
            }
        }
    }
}

fn apply_character_runs(effect: &mut EffectInstance, sheet: &Map<String, Value>) {
    let text = match effect.params.get("text").map(|p| &p.value) {
        Some(ParamValue::Text(t)) => t.clone(),
        _ => String::new(),
    };
    let n = text.chars().count().min(100_000);
    if n == 0 || sheet.get("mFontName").is_none() && sheet.get("mFillColor").is_none() {
        return;
    }
    let base_font = text_str(effect, "font");
    let base_font_style = text_str(effect, "font_style");
    let base_size = text_f64(effect, "size", 100.0) as f32;
    let base_fill = text_color(effect, "fill_color");
    let base_stroke = text_bool(effect, "stroke");
    let base_stroke_color = text_color(effect, "stroke_color");
    let base_stroke_width = text_f64(effect, "stroke_width", 4.0) as f32;
    let base_stroke_type = text_u32(effect, "stroke_type");
    let base_stroke2 = text_bool(effect, "stroke2");
    let base_stroke2_color = text_color(effect, "stroke2_color");
    let base_stroke2_width = text_f64(effect, "stroke2_width", 10.0) as f32;
    let base_stroke2_type = text_u32(effect, "stroke2_type");
    let base_faux_bold = text_bool(effect, "faux_bold");
    let base_faux_italic = text_bool(effect, "faux_italic");
    let base_underline = text_bool(effect, "underline");
    let base_strikethrough = text_bool(effect, "strikethrough");
    let base_tracking = text_f64(effect, "tracking", 0.0) as f32;
    let base_baseline = text_f64(effect, "baseline_shift", 0.0) as f32;
    let base_caps = text_u32(effect, "caps");

    let mut builder = RunBuilder { per_char: vec![CharStyle::default(); n], changed: false };
    let as_f32 = |v: &Value| value_f64(v).map(|x| x as f32);
    builder.series(sheet, "mFontName", base_font, value_str, |s, v| s.font = Some(v));
    builder.series(sheet, "mFontStyle", base_font_style, value_str, |s, v| s.font_style = Some(v));
    builder.series(sheet, "mFontSize", base_size, as_f32, |s, v| s.size = Some(v));
    builder.color(sheet, "mFillColor", "mFillAlpha", base_fill, |s, v| s.fill = Some(v));
    builder.series(sheet, "mStrokeVisible", base_stroke, value_bool, |s, v| s.stroke = Some(v));
    builder.color(sheet, "mStrokeColor", "mStrokeAlpha", base_stroke_color, |s, v| s.stroke_color = Some(v));
    builder.series(sheet, "mStrokeWidth", base_stroke_width, as_f32, |s, v| s.stroke_width = Some(v));
    builder.series(sheet, "mStrokeType", base_stroke_type, value_u32, |s, v| s.stroke_type = Some(v));
    builder.series(sheet, "mStroke2Visible", base_stroke2, value_bool, |s, v| s.stroke2 = Some(v));
    builder.color(sheet, "mStroke2Color", "mStroke2Alpha", base_stroke2_color, |s, v| s.stroke2_color = Some(v));
    builder.series(sheet, "mStroke2Width", base_stroke2_width, as_f32, |s, v| s.stroke2_width = Some(v));
    builder.series(sheet, "mStroke2Type", base_stroke2_type, value_u32, |s, v| s.stroke2_type = Some(v));
    builder.series(sheet, "mFauxBold", base_faux_bold, value_bool, |s, v| s.faux_bold = Some(v));
    builder.series(sheet, "mFauxItalic", base_faux_italic, value_bool, |s, v| s.faux_italic = Some(v));
    builder.series(sheet, "mUnderline", base_underline, value_bool, |s, v| s.underline = Some(v));
    builder.series(sheet, "mStrikethrough", base_strikethrough, value_bool, |s, v| s.strikethrough = Some(v));
    builder.series(sheet, "mTracking", base_tracking, as_f32, |s, v| s.tracking = Some(v));
    builder.series(sheet, "mBaselineShift", base_baseline, as_f32, |s, v| s.baseline_shift = Some(v));
    builder.series(sheet, "mCapsOption", base_caps, value_u32, |s, v| s.caps = Some(v));
    if !builder.changed {
        return;
    }
    let mut runs: Vec<StyleRun> = Vec::new();
    for (i, style) in builder.per_char.into_iter().enumerate() {
        if style.is_empty() {
            continue;
        }
        match runs.last_mut() {
            Some(run) if run.end == i && run.style == style => run.end = i + 1,
            _ => runs.push(StyleRun { start: i, end: i + 1, style }),
        }
    }
    if !runs.is_empty() {
        effect.layer.get_or_insert_with(Default::default).runs = runs;
    }
}

/// Apply a decoded Source Text document to a `graphic_text` layer: its text, styling and
/// per-character style ranges. Transformation parameters are read separately from the component.
pub(crate) fn apply_source_text(effect: &mut EffectInstance, document: &Value) {
    let Some(text_param) = document.get("mTextParam").and_then(Value::as_object) else {
        if let Some(text) = document.get("mText").and_then(Value::as_str) {
            effect.params.insert("text".into(), Param::new(ParamValue::Text(text.to_string())));
        }
        return;
    };
    let sheet = text_param.get("mStyleSheet").and_then(Value::as_object);
    let paragraph = text_param.get("mParagraphStyle").and_then(Value::as_object);
    let empty = Map::new();
    let style = sheet.or(paragraph).unwrap_or(&empty);
    apply_source_style(effect, style, text_param);
}
