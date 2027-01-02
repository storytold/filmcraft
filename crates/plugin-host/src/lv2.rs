//! LV2 hosting, written for FilmCraft from the LV2 specification (ISC): an LV2 bundle's Turtle
//! description gives the plug-in, its binary and its ports; the C ABI (`lv2_descriptor`,
//! `instantiate`, `connect_port`, `run`) is declared in [`ffi`].
//!
//! Parameters come from two places, as LV2 allows: input control ports (`lv2:ControlPort`, id = the
//! port's symbol) and `lv2:Parameter`s the plug-in lists as `patch:writable` (id = the parameter's
//! URI), which are sent as `patch:Set` messages in the control atom port — the way JUCE builds and
//! other modern plug-ins take their parameters. The host provides the features such plug-ins
//! require: `urid:map` / `urid:unmap`, `options:options` (block lengths, sample rate) and
//! `buf-size:boundedBlockLength`. A plug-in requiring anything else is reported, not loaded.

#[allow(unsafe_code)]
mod ffi;
mod ttl;

use std::path::{Path, PathBuf};

use filmcraft_project::plugin::{PluginDescriptor, PluginFormat, PluginParam, PluginParamKind};
use filmcraft_render::plugins::PluginInstance;
use ttl::{Graph, Node};

pub(crate) const LV2: &str = "http://lv2plug.in/ns/lv2core#";
const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
const RDFS_SEE_ALSO: &str = "http://www.w3.org/2000/01/rdf-schema#seeAlso";
const RDFS_RANGE: &str = "http://www.w3.org/2000/01/rdf-schema#range";
const RDF_VALUE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#value";
const DOAP_NAME: &str = "http://usefulinc.com/ns/doap#name";
const FOAF_NAME: &str = "http://xmlns.com/foaf/0.1/name";
const DOAP_MAINTAINER: &str = "http://usefulinc.com/ns/doap#maintainer";
const PATCH_WRITABLE: &str = "http://lv2plug.in/ns/ext/patch#writable";
const ATOM_PORT: &str = "http://lv2plug.in/ns/ext/atom#AtomPort";
const ATOM: &str = "http://lv2plug.in/ns/ext/atom#";
const RSZ_MINIMUM: &str = "http://lv2plug.in/ns/ext/resize-port#minimumSize";
const UNITS_UNIT: &str = "http://lv2plug.in/ns/extensions/units#unit";

/// The features a plug-in may require (the host passes them all; `boundedBlockLength` is a promise).
pub(crate) const SUPPORTED_FEATURES: &[&str] = &[
    "http://lv2plug.in/ns/ext/urid#map",
    "http://lv2plug.in/ns/ext/urid#unmap",
    "http://lv2plug.in/ns/ext/options#options",
    "http://lv2plug.in/ns/ext/buf-size#boundedBlockLength",
    "http://lv2plug.in/ns/lv2core#isLive",
    "http://lv2plug.in/ns/lv2core#hardRTCapable",
    "http://lv2plug.in/ns/lv2core#inPlaceBroken",
];

fn lv2(term: &str) -> String {
    format!("{LV2}{term}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PortKind {
    Audio,
    Control,
    Atom,
    /// `lv2:CVPort`: audio-rate control, connected to a scratch buffer.
    Cv,
    /// A port of a type the host does not know (an `ev:EventPort`, say): left unconnected (null)
    /// when `lv2:connectionOptional`, else the plug-in is refused.
    Other,
}

/// What a control port is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Designation {
    None,
    /// `lv2:enabled`: 1 while processing.
    Enabled,
    /// `lv2:freeWheeling`: 1 when not in real time.
    FreeWheeling,
    /// `lv2:latency` (or `lv2:reportsLatency`): an output reporting the latency in frames.
    Latency,
    /// `lv2:control` on an atom port: where parameter messages go.
    Control,
}

#[derive(Clone, Debug)]
pub(crate) struct Port {
    /// `lv2:isSideChain`: an audio input that is not part of the main signal (fed silence).
    pub side_chain: bool,
    pub index: u32,
    pub kind: PortKind,
    pub input: bool,
    pub symbol: String,
    pub name: String,
    pub default: f32,
    pub min: f32,
    pub max: f32,
    pub designation: Designation,
    /// Atom ports: the buffer size the plug-in needs.
    pub min_size: usize,
    pub toggled: bool,
    pub integer: bool,
    pub enumeration: Vec<(String, f64)>,
    pub unit: String,
    /// `lv2:connectionOptional`: the plug-in runs with the port unconnected.
    pub optional: bool,
    /// `lv2:sampleRate`: its default and bounds are fractions of the sample rate (the value the
    /// port gets is the fraction times the processing rate).
    pub sample_rate: bool,
    /// Atom ports: takes `patch` messages (says so in `atom:supports`, or names no event type).
    pub patch: bool,
    /// `rsz:asLargeAs`: the symbols of the ports whose buffers this one is at least as large as.
    pub as_large_as: Vec<String>,
}

/// A plug-in as its bundle describes it.
/// The atom type of a `patch:writable` parameter's value, as sent in a `patch:Set`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ValueType {
    Float,
    Double,
    Int,
    Long,
    Bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Bundle {
    pub uri: String,
    pub name: String,
    pub vendor: String,
    pub binary: PathBuf,
    pub bundle: PathBuf,
    pub ports: Vec<Port>,
    /// `patch:writable` parameters.
    pub params: Vec<PluginParam>,
    /// The atom type each of those takes (`rdfs:range`), by URI.
    pub value_types: Vec<(String, ValueType)>,
    /// Required features the host does not provide.
    pub unsupported: Vec<String>,
}

/// The `file:` URI of `path`, made absolute first (a relative path has no file URI).
fn file_uri(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    // `#` and `?` would start a fragment or query in the URI (a folder named `Audio #1`)
    let s = abs.to_string_lossy().replace('\\', "/").replace('%', "%25").replace(' ', "%20").replace('#', "%23").replace('?', "%3F");
    if s.starts_with('/') { format!("file://{s}") } else { format!("file:///{s}") }
}

fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let decoded = ttl::percent_decode(rest);
    // `file:///C:/x` on Windows
    let b = decoded.as_bytes();
    let trimmed = if b.len() > 3 && b[0] == b'/' && b[2] == b':' { decoded[1..].to_string() } else { decoded };
    Some(PathBuf::from(trimmed))
}

/// Largest description file read.
const MAX_TTL: u64 = 16 << 20;

fn read_ttl(g: &mut Graph, path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() > MAX_TTL {
        return Err(format!("{} is too large", path.display()));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    ttl::parse_into(g, &text, &file_uri(path)).map_err(|e| format!("{}: {e}", path.display()))
}

fn number(g: &Graph, s: &Node, p: &str) -> Option<f64> {
    g.object(s, p).and_then(Node::number)
}

fn text(g: &Graph, s: &Node, p: &str) -> Option<String> {
    g.object(s, p).and_then(Node::text).map(str::to_string)
}

fn scale_points(g: &Graph, s: &Node) -> Vec<(String, f64)> {
    let mut points: Vec<(String, f64)> =
        g.objects(s, &lv2("scalePoint")).filter_map(|sp| Some((text(g, sp, RDFS_LABEL)?, number(g, sp, RDF_VALUE)?))).collect();
    points.sort_by(|a, b| a.1.total_cmp(&b.1));
    points
}

fn designation(g: &Graph, s: &Node) -> Designation {
    if g.has(s, &lv2("portProperty"), &lv2("reportsLatency")) {
        return Designation::Latency;
    }
    match g.object(s, &lv2("designation")).and_then(Node::iri) {
        Some(d) if d == lv2("enabled") => Designation::Enabled,
        Some(d) if d == lv2("freeWheeling") => Designation::FreeWheeling,
        Some(d) if d == lv2("latency") => Designation::Latency,
        Some(d) if d == lv2("control") => Designation::Control,
        _ => Designation::None,
    }
}

fn read_port(g: &Graph, p: &Node) -> Option<Port> {
    let index = number(g, p, &lv2("index"))?;
    if !(0.0..=4096.0).contains(&index) || index.fract() != 0.0 {
        return None;
    }
    let is = |class: &str| g.has(p, ttl::RDF_TYPE, class);
    let kind = if is(&lv2("AudioPort")) {
        PortKind::Audio
    } else if is(&lv2("ControlPort")) {
        PortKind::Control
    } else if is(ATOM_PORT) {
        // the host gives an atom port an `atom:Sequence`: a port that takes no sequence is of a
        // type it cannot serve (refused when mandatory, left unconnected when optional)
        let buffer_type = format!("{ATOM}bufferType");
        let types: Vec<&str> = g.objects(p, &buffer_type).filter_map(Node::iri).collect();
        if types.is_empty() || types.iter().any(|t| *t == format!("{ATOM}Sequence")) { PortKind::Atom } else { PortKind::Other }
    } else if is(&lv2("CVPort")) {
        PortKind::Cv
    } else {
        PortKind::Other
    };
    let num = |t: &str| number(g, p, &lv2(t)).map(|v| v as f32);
    let (min, max) = (num("minimum").unwrap_or(0.0), num("maximum").unwrap_or(1.0));
    Some(Port {
        index: index as u32,
        kind,
        input: is(&lv2("InputPort")),
        symbol: text(g, p, &lv2("symbol")).unwrap_or_default(),
        name: text(g, p, &lv2("name")).unwrap_or_default(),
        default: num("default").unwrap_or(min).clamp(min.min(max), max.max(min)),
        min,
        max,
        designation: designation(g, p),
        // as declared (a size past `MAX_ATOM_BUFFER` refuses the plug-in: a smaller buffer than it
        // relies on would be written past)
        min_size: number(g, p, RSZ_MINIMUM).map_or(0, |v| if v.is_finite() { v.max(0.0).min(usize::MAX as f64) as usize } else { usize::MAX }),
        toggled: g.has(p, &lv2("portProperty"), &lv2("toggled")),
        integer: g.has(p, &lv2("portProperty"), &lv2("integer")),
        enumeration: if g.has(p, &lv2("portProperty"), &lv2("enumeration")) { scale_points(g, p) } else { Vec::new() },
        unit: if g.has(p, &lv2("portProperty"), &lv2("sampleRate")) { "× sample rate".to_string() } else { unit_symbol(g, p) },
        sample_rate: g.has(p, &lv2("portProperty"), &lv2("sampleRate")),
        optional: g.has(p, &lv2("portProperty"), &lv2("connectionOptional")),
        side_chain: g.has(p, &lv2("portProperty"), &lv2("isSideChain")),
        patch: {
            let supports = format!("{ATOM}supports");
            let mut types = g.objects(p, &supports).filter_map(Node::iri).peekable();
            types.peek().is_none() || types.any(|t| t.starts_with(PATCH_NS))
        },
        as_large_as: g
            .objects(p, RSZ_AS_LARGE_AS)
            .filter_map(|n| n.text().or_else(|| n.iri().and_then(|i| i.rsplit(['#', '/']).next())))
            .map(str::to_string)
            .collect(),
    })
}

/// A short unit label from `units:unit` (`units:db` → `dB`).
fn unit_symbol(g: &Graph, s: &Node) -> String {
    let Some(u) = g.object(s, UNITS_UNIT).and_then(Node::iri) else { return String::new() };
    match u.rsplit('#').next().unwrap_or("") {
        "db" => "dB",
        "hz" => "Hz",
        "khz" => "kHz",
        "ms" => "ms",
        "s" => "s",
        "pc" => "%",
        "semitone12TET" => "st",
        "cent" => "ct",
        "bpm" => "BPM",
        "frame" => "frames",
        _ => "",
    }
    .to_string()
}

const PATCH_NS: &str = "http://lv2plug.in/ns/ext/patch#";
const RSZ_AS_LARGE_AS: &str = "http://lv2plug.in/ns/ext/resize-port#asLargeAs";

/// Raises each port's size to that of the port its `rsz:asLargeAs` names (chains included).
fn resolve_as_large_as(ports: &mut [Port]) {
    // sizes only grow and each pass carries them one link further, so a cycle ends too
    for _ in 0..ports.len() {
        let sizes: Vec<(String, usize)> = ports.iter().map(|p| (p.symbol.clone(), p.min_size)).collect();
        for port in ports.iter_mut() {
            for other in sizes.iter().filter(|x| port.as_large_as.contains(&x.0)) {
                port.min_size = port.min_size.max(other.1);
            }
        }
    }
}

/// The largest atom buffer a port may ask for (`rsz:minimumSize`).
pub(crate) const MAX_ATOM_BUFFER: usize = 64 << 20;

/// What makes a parameter: its id and name, (min, max, default), and its kind.
struct ParamSpec {
    id: String,
    name: String,
    range: (f64, f64, f64),
    toggled: bool,
    integer: bool,
    choices: Vec<(String, f64)>,
    unit: String,
}

fn param(s: ParamSpec) -> PluginParam {
    let (mut min, mut max, mut default) = s.range;
    let kind = if !s.choices.is_empty() {
        PluginParamKind::Choice { options: s.choices }
    } else if s.toggled {
        // LV2 reads a toggle as off when nonpositive and on when positive, whatever its declared
        // range: off is 0 and on is 1 (so a positive default is on, and off sends 0)
        default = if default > 0.0 { 1.0 } else { 0.0 };
        (min, max) = (0.0, 1.0);
        PluginParamKind::Toggle
    } else {
        PluginParamKind::Number { unit: s.unit, integer: s.integer }
    };
    PluginParam { id: s.id, name: s.name, min, max, default: default.clamp(min.min(max), max.max(min)), kind, display: Vec::new() }
}

/// The `patch:writable` parameters of plug-in `p`, and the atom type of each.
fn writable_params(g: &Graph, p: &Node) -> (Vec<PluginParam>, Vec<(String, ValueType)>) {
    let mut params = Vec::new();
    let mut types = Vec::new();
    for prm in g.objects(p, PATCH_WRITABLE) {
        let Some(id) = prm.iri() else { continue };
        let range = g.object(prm, RDFS_RANGE).and_then(Node::iri).unwrap_or("");
        let kind = range.strip_prefix(ATOM).unwrap_or("");
        let value_type = match kind {
            "Float" => ValueType::Float,
            "Double" => ValueType::Double,
            "Int" => ValueType::Int,
            "Long" => ValueType::Long,
            "Bool" => ValueType::Bool,
            _ => continue, // paths, strings: not values Effect Controls can edit
        };
        let label = text(g, prm, RDFS_LABEL).unwrap_or_else(|| id.rsplit([':', '#', '/']).next().unwrap_or(id).to_string());
        // a bypass the plug-in offers is the effect's own on/off switch in FilmCraft
        if label.eq_ignore_ascii_case("bypass") {
            continue;
        }
        types.push((id.to_string(), value_type));
        let min = number(g, prm, &lv2("minimum")).unwrap_or(0.0);
        let max = number(g, prm, &lv2("maximum")).unwrap_or(1.0);
        params.push(param(ParamSpec {
            id: id.to_string(),
            name: label,
            range: (min, max, default_of(g, prm, kind == "Bool").unwrap_or(min)),
            toggled: kind == "Bool" || g.has(prm, &lv2("portProperty"), &lv2("toggled")),
            integer: matches!(kind, "Int" | "Long") || g.has(prm, &lv2("portProperty"), &lv2("integer")),
            choices: if g.has(prm, &lv2("portProperty"), &lv2("enumeration")) { scale_points(g, prm) } else { Vec::new() },
            unit: unit_symbol(g, prm),
        }));
    }
    (params, types)
}

/// A parameter's `lv2:default`: for a boolean also the Turtle `true` / `false` (1 / 0).
fn default_of(g: &Graph, prm: &Node, boolean: bool) -> Option<f64> {
    let d = g.object(prm, &lv2("default"))?;
    match d.text().map(str::trim) {
        Some("true") if boolean => Some(1.0),
        Some("false") if boolean => Some(0.0),
        _ => d.number(),
    }
}

/// Reads a bundle: its manifest, the files it points to, and the plug-ins they describe.
pub(crate) fn read_bundle(dir: &Path) -> Result<Vec<Bundle>, String> {
    let mut g = Graph::default();
    read_ttl(&mut g, &dir.join("manifest.ttl"))?;
    let plugins = g.subjects_of_type(&lv2("Plugin"));
    // the files the manifest points to describe the plug-ins (ports, parameters)
    let mut extra: Vec<PathBuf> = Vec::new();
    for p in &plugins {
        for f in g.objects(p, RDFS_SEE_ALSO).filter_map(Node::iri).filter_map(uri_to_path) {
            if f.starts_with(dir) && !extra.contains(&f) {
                extra.push(f);
            }
        }
    }
    for f in &extra {
        read_ttl(&mut g, f)?;
    }
    let mut out = Vec::new();
    for p in plugins {
        let Some(uri) = p.iri().map(str::to_string) else { continue };
        let Some(binary) = g.object(&p, &lv2("binary")).and_then(Node::iri).and_then(uri_to_path) else { continue };
        let port = lv2("port");
        // a repeated `lv2:port <x>` triple is one port (an RDF graph is a set): only distinct
        // port nodes count, so two different ones sharing an index are still refused
        let mut declared: Vec<&Node> = Vec::new();
        for n in g.objects(&p, &port) {
            if !declared.contains(&n) {
                declared.push(n);
            }
        }
        let mut ports: Vec<Port> = declared.iter().filter_map(|n| read_port(&g, n)).collect();
        ports.sort_by_key(|x| x.index);
        resolve_as_large_as(&mut ports);
        let (mut params, mut value_types) = writable_params(&g, &p);
        // `patch:writable` values are sent as messages on an input atom port that takes them: without one they
        // would never reach the plug-in, so they are not offered
        if !ports.iter().any(|x| x.kind == PortKind::Atom && x.input && x.patch) {
            params.clear();
            value_types.clear();
        }
        let mut unsupported: Vec<String> =
            g.objects(&p, &lv2("requiredFeature")).filter_map(Node::iri).filter(|f| !SUPPORTED_FEATURES.contains(f)).map(str::to_string).collect();
        // every port is connected by its index: a port without a valid index, two ports with one,
        // or a gap would leave a port the plug-in uses unconnected
        if ports.len() != declared.len() {
            unsupported.push("a port without a valid lv2:index".into());
        } else if ports.iter().enumerate().any(|(i, x)| x.index as usize != i) {
            unsupported.push("port indexes that are not 0, 1, 2… once each".into());
        }
        for port in ports.iter().filter(|x| x.min_size > MAX_ATOM_BUFFER) {
            unsupported.push(format!(
                "port {} ({}) needs a buffer of {} bytes, more than the {MAX_ATOM_BUFFER} FilmCraft gives",
                port.index, port.symbol, port.min_size
            ));
        }
        // a port of a type the host cannot give a buffer of the right kind must be optional
        for port in ports.iter().filter(|x| x.kind == PortKind::Other && !x.optional) {
            unsupported.push(format!("port {} ({}) of a type FilmCraft does not support", port.index, port.symbol));
        }
        let vendor = g.object(&p, DOAP_MAINTAINER).and_then(|m| text(&g, m, FOAF_NAME)).unwrap_or_default();
        let name = text(&g, &p, DOAP_NAME).unwrap_or_else(|| uri.clone());
        out.push(Bundle { uri, name, vendor, binary, bundle: dir.to_path_buf(), ports, params, value_types, unsupported });
    }
    Ok(out)
}

impl Bundle {
    /// The control ports that are parameters (not enabled / free-wheeling / latency).
    pub(crate) fn param_ports(&self) -> impl Iterator<Item = &Port> {
        self.ports.iter().filter(|p| p.kind == PortKind::Control && p.input && p.designation == Designation::None)
    }

    fn audio(&self, input: bool) -> u32 {
        self.ports.iter().filter(|p| p.kind == PortKind::Audio && p.input == input).count() as u32
    }

    /// Every native binding the host makes from the description (each port's index, type,
    /// direction, role and needs; each writable parameter's atom type; the binary), as a stable
    /// fingerprint: compared before a start, so a description edited since the scan never
    /// connects a buffer of the wrong kind to a port.
    fn native_layout(&self) -> String {
        let mut text = format!("binary {}\n", self.binary.display());
        for p in &self.ports {
            text.push_str(&format!(
                "port {} {:?} {} {:?} {} {} {} {:?}\n",
                p.index, p.kind, p.input, p.designation, p.min_size, p.optional, p.sample_rate, p.symbol
            ));
            // only when it says so, so the layouts saved for other plug-ins still match
            if p.kind == PortKind::Atom && !p.patch {
                text.push_str("no patch\n");
            }
        }
        for (uri, t) in &self.value_types {
            text.push_str(&format!("value {uri:?} {t:?}\n"));
        }
        // FNV-1a: the same on every run and toolchain (the scan is saved between runs)
        let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
        format!("lv2:{hash:016x}")
    }

    fn descriptor(&self) -> PluginDescriptor {
        let mut params: Vec<PluginParam> = self
            .param_ports()
            .map(|p| {
                param(ParamSpec {
                    id: p.symbol.clone(),
                    name: if p.name.is_empty() { p.symbol.clone() } else { p.name.clone() },
                    range: (f64::from(p.min), f64::from(p.max), f64::from(p.default)),
                    toggled: p.toggled,
                    integer: p.integer,
                    choices: p.enumeration.clone(),
                    unit: p.unit.clone(),
                })
            })
            .collect();
        params.extend(self.params.iter().cloned());
        PluginDescriptor {
            format: PluginFormat::Lv2,
            uid: self.uri.clone(),
            name: self.name.clone(),
            vendor: self.vendor.clone(),
            version: String::new(),
            path: self.bundle.to_string_lossy().into_owned(),
            params,
            inputs: self.audio(true),
            outputs: self.audio(false),
            native_layout: self.native_layout(),
        }
    }
}

/// Why a bundle's binary may not be loaded: its description names one outside the bundle folder
/// (after links), which the scan of a plug-in folder does not vouch for. `None`: it is inside.
fn binary_outside(b: &Bundle) -> Option<String> {
    // a binary that is not there (it fails to load anyway): where its folder is
    let bin = std::fs::canonicalize(&b.binary).or_else(|_| b.binary.parent().map_or_else(|| Err(std::io::ErrorKind::NotFound.into()), std::fs::canonicalize));
    let inside = match (bin, std::fs::canonicalize(&b.bundle)) {
        (Ok(bin), Ok(dir)) => bin.starts_with(&dir),
        _ => false,
    };
    (!inside).then(|| format!("its binary {} is outside its bundle", b.binary.display()))
}

/// The audio effects in one `.lv2` bundle.
/// The effects of one bundle, and why each plug-in it holds but cannot run was left out.
pub(crate) fn scan(dir: &Path) -> Result<(Vec<PluginDescriptor>, Vec<String>), String> {
    let mut out = Vec::new();
    let mut refused = Vec::new();
    for b in read_bundle(dir)? {
        if let Some(why) = binary_outside(&b) {
            refused.push(format!("{}: {why}", b.name));
            continue;
        }
        if !b.unsupported.is_empty() {
            refused.push(format!("{} needs {}", b.name, b.unsupported.join(", ")));
            continue;
        }
        let d = b.descriptor();
        if d.inputs == 0 || d.outputs == 0 {
            continue; // an instrument or analyser, not an effect
        }
        out.push(d);
    }
    Ok((out, refused.into_iter().map(|r| if r.contains(" is outside its bundle") { r } else { format!("unsupported LV2 features: {r}") }).collect()))
}

/// The identity of the binary the bundle's description names for `d`
/// ([`ffi::executable_identity`]). The description is read once per bundle, plug-in and scan.
pub(crate) fn executable_identity(d: &PluginDescriptor) -> Option<(String, u64, u128)> {
    type Binaries = std::collections::HashMap<(String, String), Option<PathBuf>>;
    static MEMO: std::sync::Mutex<(u64, Option<Binaries>)> = std::sync::Mutex::new((0, None));
    let generation = filmcraft_project::plugin::generation();
    let key = (d.path.clone(), d.uid.clone());
    let known = {
        let memo = MEMO.lock().unwrap_or_else(|e| e.into_inner());
        if memo.0 == generation { memo.1.as_ref().and_then(|m| m.get(&key).cloned()) } else { None }
    };
    let binary = match known {
        Some(b) => b,
        None => {
            let b = read_bundle(Path::new(&d.path)).ok().and_then(|bs| bs.into_iter().find(|b| b.uri == d.uid)).map(|b| b.binary);
            let mut memo = MEMO.lock().unwrap_or_else(|e| e.into_inner());
            if memo.0 != generation {
                *memo = (generation, None);
            }
            memo.1.get_or_insert_with(Default::default).insert(key, b.clone());
            b
        }
    };
    ffi::executable_identity(&binary?)
}

pub(crate) fn instantiate(d: &PluginDescriptor, sample_rate: f32, channels: usize, max_block: usize, offline: bool) -> Result<Box<dyn PluginInstance>, String> {
    let bundle = read_bundle(Path::new(&d.path))?.into_iter().find(|b| b.uri == d.uid).ok_or_else(|| format!("{} is no longer in {}", d.uid, d.path))?;
    if let Some(why) = binary_outside(&bundle) {
        return Err(why);
    }
    if !bundle.unsupported.is_empty() {
        return Err(format!("needs unsupported features: {}", bundle.unsupported.join(", ")));
    }
    // the ports and parameters are the ones the scan admitted: a bundle edited since is scanned again
    if bundle.descriptor() != *d {
        return Err(format!("{} changed since the plug-ins were scanned; rescan the plug-in folders", d.path));
    }
    ffi::start(&bundle, d, sample_rate, channels, max_block, offline)
}

// ------------------------------------------------------------------ the editor

#[cfg(target_os = "linux")]
const UI: &str = "http://lv2plug.in/ns/extensions/ui#";

/// The features an X11 UI may require.
#[cfg(target_os = "linux")]
pub(crate) const UI_FEATURES: &[&str] = &[
    "http://lv2plug.in/ns/ext/urid#map",
    "http://lv2plug.in/ns/ext/urid#unmap",
    "http://lv2plug.in/ns/ext/options#options",
    "http://lv2plug.in/ns/ext/buf-size#boundedBlockLength",
    "http://lv2plug.in/ns/extensions/ui#parent",
    "http://lv2plug.in/ns/extensions/ui#resize",
    "http://lv2plug.in/ns/extensions/ui#idleInterface",
    "http://lv2plug.in/ns/extensions/ui#noUserResize",
    "http://lv2plug.in/ns/extensions/ui#fixedSize",
    INSTANCE_ACCESS,
];

/// The feature that hands a UI the plug-in instance it edits.
#[cfg(target_os = "linux")]
pub(crate) const INSTANCE_ACCESS: &str = "http://lv2plug.in/ns/ext/instance-access";

/// A plug-in's X11 UI as its bundle describes it.
#[cfg(target_os = "linux")]
pub(crate) struct UiInfo {
    pub uri: String,
    pub binary: PathBuf,
    /// It requires `instance-access`: it edits an instance of the plug-in directly.
    pub instance_access: bool,
    /// It asks that the user cannot resize its window.
    pub fixed_size: bool,
}

/// The first X11 UI of plug-in `uri` in bundle `dir` that the host can run: a binary inside the
/// bundle and no required feature it lacks.
#[cfg(target_os = "linux")]
fn read_ui(dir: &Path, uri: &str) -> Option<UiInfo> {
    let mut g = Graph::default();
    read_ttl(&mut g, &dir.join("manifest.ttl")).ok()?;
    // the description of the plug-in, then of the UIs it names
    let mut read = Vec::new();
    let mut see_also = |g: &mut Graph, node: &Node| {
        let files: Vec<PathBuf> =
            g.objects(node, RDFS_SEE_ALSO).filter_map(Node::iri).filter_map(uri_to_path).filter(|f| f.starts_with(dir) && !read.contains(f)).collect();
        for f in files {
            // a file that does not parse leaves its triples out
            let _ = read_ttl(g, &f);
            read.push(f);
        }
    };
    let plugin = g.subjects_of_type(&lv2("Plugin")).into_iter().find(|p| p.iri() == Some(uri))?;
    see_also(&mut g, &plugin);
    let uis: Vec<Node> = g.objects(&plugin, &format!("{UI}ui")).cloned().collect();
    for ui in &uis {
        see_also(&mut g, ui);
    }
    uis.iter().find_map(|ui| {
        if !g.has(ui, ttl::RDF_TYPE, &format!("{UI}X11UI")) {
            return None;
        }
        let missing = g.objects(ui, &lv2("requiredFeature")).filter_map(Node::iri).any(|f| !UI_FEATURES.contains(&f));
        let binary = g.object(ui, &format!("{UI}binary")).or_else(|| g.object(ui, &lv2("binary"))).and_then(Node::iri).and_then(uri_to_path)?;
        let asks = |predicate: &str, feature: &str| g.objects(ui, &lv2(predicate)).filter_map(Node::iri).any(|f| f == feature);
        let instance_access = asks("requiredFeature", INSTANCE_ACCESS);
        let fixed_size =
            ["noUserResize", "fixedSize"].iter().any(|f| asks("requiredFeature", &format!("{UI}{f}")) || asks("optionalFeature", &format!("{UI}{f}")));
        (!missing).then(|| ui.iri().map(|u| UiInfo { uri: u.to_string(), binary, instance_access, fixed_size })).flatten()
    })
}

/// The bundle and X11 UI of `d`, checked as a start checks them: the description is the scanned
/// one and the UI binary is inside the bundle.
#[cfg(target_os = "linux")]
fn editor_of(d: &PluginDescriptor) -> Result<(Bundle, UiInfo), String> {
    let bundle = read_bundle(Path::new(&d.path))?.into_iter().find(|b| b.uri == d.uid).ok_or_else(|| format!("{} is no longer in {}", d.uid, d.path))?;
    if let Some(why) = binary_outside(&bundle) {
        return Err(why);
    }
    if bundle.descriptor() != *d {
        return Err(format!("{} changed since the plug-ins were scanned; rescan the plug-in folders", d.path));
    }
    let ui = read_ui(&bundle.bundle, &bundle.uri).ok_or("this plug-in has no X11 editor FilmCraft can open")?;
    let as_binary = Bundle { binary: ui.binary.clone(), ..bundle.clone() };
    if let Some(why) = binary_outside(&as_binary) {
        return Err(why);
    }
    Ok((bundle, ui))
}

#[cfg(target_os = "linux")]
pub(crate) fn has_editor(d: &PluginDescriptor) -> bool {
    editor_of(d).is_ok()
}

#[cfg(target_os = "linux")]
pub(crate) fn open_editor(
    d: &PluginDescriptor,
    title: &str,
    values: &[f64],
    events: std::sync::Arc<dyn filmcraft_render::plugins::EditorEvents>,
) -> Result<Box<dyn filmcraft_render::plugins::EditorWindow>, String> {
    let (bundle, ui) = editor_of(d)?;
    ffi::ui::open(bundle, ui, d, title, values, events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_toggle_is_off_at_zero_and_on_at_one_whatever_its_declared_range() {
        let spec = |range| ParamSpec { id: "t".into(), name: "T".into(), range, toggled: true, integer: false, choices: Vec::new(), unit: String::new() };
        let on = param(spec((0.0, 127.0, 1.0)));
        assert_eq!((on.min, on.max, on.default), (0.0, 1.0, 1.0), "a positive default is on");
        assert!(on.default_value() == filmcraft_project::ParamValue::Bool(true), "{:?}", on.default_value());
        let off = param(spec((5.0, 10.0, 5.0)));
        assert_eq!((off.min, off.max), (0.0, 1.0));
        assert_eq!(off.default, 1.0, "5 is positive: on");
        assert_eq!(off.plain(0.0), 0.0, "off sends a nonpositive value");
        let zero = param(spec((-1.0, 1.0, 0.0)));
        assert_eq!(zero.default, 0.0, "zero is off");
    }

    #[test]
    fn an_atom_port_asking_for_more_than_the_limit_refuses_the_plugin() {
        let root = std::env::temp_dir().join(format!("fc-lv2-bigatom-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("Big.lv2");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("big.so"), b"").unwrap();
        std::fs::write(
            dir.join("manifest.ttl"),
            "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n@prefix atom: <http://lv2plug.in/ns/ext/atom#> .\n@prefix rsz: <http://lv2plug.in/ns/ext/resize-port#> .\n\
             <urn:test:big> a lv2:Plugin ; lv2:binary <big.so> ;\n\
             lv2:port [ a lv2:AudioPort , lv2:InputPort ; lv2:index 0 ; lv2:symbol \"in\" ] , [ a lv2:AudioPort , lv2:OutputPort ; lv2:index 1 ; lv2:symbol \"out\" ] ,\n\
             [ a atom:AtomPort , lv2:InputPort ; atom:bufferType atom:Sequence ; lv2:index 2 ; lv2:symbol \"ctl\" ; rsz:minimumSize 100000000 ] .\n",
        )
        .unwrap();
        let (found, refused) = scan(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(found.is_empty(), "{found:?}");
        assert!(refused.iter().any(|r| r.contains("100000000 bytes")), "{refused:?}");
    }

    #[test]
    fn atom_ports_say_their_size_and_what_they_take() {
        let root = std::env::temp_dir().join(format!("fc-lv2-atoms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("Atoms.lv2");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.ttl"),
            "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n@prefix atom: <http://lv2plug.in/ns/ext/atom#> .\n@prefix rsz: <http://lv2plug.in/ns/ext/resize-port#> .\n\
             @prefix patch: <http://lv2plug.in/ns/ext/patch#> .\n@prefix midi: <http://lv2plug.in/ns/ext/midi#> .\n@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
             <urn:test:p> a lv2:Parameter ; rdfs:range atom:Float .\n\
             <urn:test:atoms> a lv2:Plugin ; lv2:binary <a.so> ; patch:writable <urn:test:p> ;\n\
             lv2:port [ a atom:AtomPort , lv2:OutputPort ; lv2:index 0 ; lv2:symbol \"out\" ; rsz:asLargeAs \"small\" , \"in\" ] ,\n\
             [ a atom:AtomPort , lv2:InputPort ; lv2:index 2 ; lv2:symbol \"small\" ; rsz:minimumSize 16384 ; atom:supports midi:MidiEvent ] ,\n\
             [ a atom:AtomPort , lv2:InputPort ; lv2:index 1 ; lv2:symbol \"in\" ; rsz:minimumSize 65536 ; atom:supports midi:MidiEvent ] .\n",
        )
        .unwrap();
        let b = read_bundle(&dir).unwrap().remove(0);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!((b.ports[0].min_size, b.ports[1].min_size), (65536, 65536), "as large as the largest input it names");
        assert!(b.ports[0].patch && !b.ports[1].patch);
        assert!(b.params.is_empty(), "no input takes its messages");
    }

    #[cfg(unix)]
    #[test]
    fn a_bundle_whose_binary_is_outside_it_is_refused() {
        let root = std::env::temp_dir().join(format!("fc-lv2-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("Out.lv2");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(root.join("elsewhere.so"), b"").unwrap();
        // named outside, and inside through a link that leads out
        std::os::unix::fs::symlink(root.join("elsewhere.so"), dir.join("linked.so")).unwrap();
        for binary in ["../elsewhere.so", "linked.so"] {
            std::fs::write(
                dir.join("manifest.ttl"),
                format!(
                    "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n<urn:test:out> a lv2:Plugin , lv2:Plugin ; lv2:binary <{binary}> ;\n\
                     lv2:port [ a lv2:AudioPort , lv2:InputPort ; lv2:index 0 ; lv2:symbol \"in\" ] , [ a lv2:AudioPort , lv2:OutputPort ; lv2:index 1 ; lv2:symbol \"out\" ] .\n"
                ),
            )
            .unwrap();
            let (found, refused) = scan(&dir).unwrap();
            assert!(found.is_empty(), "{binary}: {found:?}");
            assert!(refused.iter().any(|r| r.contains("outside its bundle")), "{binary}: {refused:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_bundle_with_ports_and_writable_parameters_becomes_a_descriptor() {
        let root = std::env::temp_dir().join(format!("fc-lv2-read-{}", std::process::id()));
        let dir = root.join("Test Gain.lv2");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.ttl"),
            "@prefix lv2: <http://lv2plug.in/ns/lv2core#> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
             <urn:test:gain> a lv2:Plugin ; lv2:binary <Test%20Gain.so> ; rdfs:seeAlso <dsp.ttl> .\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("dsp.ttl"),
            "@prefix lv2: <http://lv2plug.in/ns/lv2core#> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
             @prefix atom: <http://lv2plug.in/ns/ext/atom#> . @prefix patch: <http://lv2plug.in/ns/ext/patch#> .\n\
             @prefix doap: <http://usefulinc.com/ns/doap#> . @prefix plug: <urn:test:gain:> .\n\
             plug:level a lv2:Parameter ; rdfs:label \"Level\" ; rdfs:range atom:Float ; lv2:default 0 ; lv2:minimum -24 ; lv2:maximum 12 .\n\
             <urn:test:gain> a lv2:Plugin ; doap:name \"Test Gain\" ; patch:writable plug:level ;\n\
             lv2:requiredFeature <http://lv2plug.in/ns/ext/urid#map> ;\n\
             lv2:port [ a lv2:InputPort , lv2:AudioPort ; lv2:index 0 ; lv2:symbol \"in\" ] ,\n\
             [ a lv2:OutputPort , lv2:AudioPort ; lv2:index 1 ; lv2:symbol \"out\" ] ,\n\
             [ a lv2:InputPort , lv2:ControlPort ; lv2:index 2 ; lv2:symbol \"mute\" ; lv2:name \"Mute\" ; lv2:default 0 ; lv2:minimum 0 ; lv2:maximum 1 ; lv2:portProperty lv2:toggled ] ,\n\
             [ a lv2:InputPort , lv2:ControlPort ; lv2:index 3 ; lv2:symbol \"enabled\" ; lv2:designation lv2:enabled ] ,\n\
             [ a lv2:InputPort , atom:AtomPort ; lv2:index 4 ; lv2:symbol \"control\" ; atom:bufferType atom:Sequence ] .\n",
        )
        .unwrap();
        let (found, refused) = scan(&dir).unwrap();
        assert_eq!((found.len(), refused.len()), (1, 0));
        let d = &found[0];
        assert_eq!((d.name.as_str(), d.inputs, d.outputs), ("Test Gain", 1, 1));
        assert!(d.param("mute").is_some_and(|p| p.kind == PluginParamKind::Toggle));
        assert!(d.param("urn:test:gain:level").is_some_and(|p| p.min < p.default && p.default < p.max));
        assert!(d.param("enabled").is_none(), "a designated port is not a parameter");
        let b = &read_bundle(&dir).unwrap()[0];
        assert_eq!(b.binary, dir.join("Test Gain.so"));
        // without the atom port the level could not be sent: it is not offered
        let dsp = std::fs::read_to_string(dir.join("dsp.ttl")).unwrap();
        let cut = dsp.find(" ,\n[ a lv2:InputPort , atom:AtomPort").unwrap();
        std::fs::write(dir.join("dsp.ttl"), format!("{} .\n", &dsp[..cut])).unwrap();
        let (found, _) = scan(&dir).unwrap();
        assert!(found[0].param("urn:test:gain:level").is_none(), "a writable parameter with no atom port");
        assert!(found[0].param("mute").is_some(), "the port controls stay");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_with_a_hash_in_its_name_keeps_its_bundle_files() {
        // an absolute folder of this system (on Windows `/tmp` would gain the current drive)
        let dir = std::env::temp_dir().join("Audio #1").join("Gain.lv2");
        let uri = file_uri(&dir.join("manifest.ttl"));
        assert!(uri.starts_with("file:///") && uri.ends_with("/Audio%20%231/Gain.lv2/manifest.ttl"), "{uri}");
        assert!(!uri.contains('#'), "{uri}");
        assert_eq!(uri_to_path(&ttl::resolve(&uri, "dsp.ttl")), Some(dir.join("dsp.ttl")), "{uri}");
    }

    #[test]
    fn a_relative_path_gets_the_file_uri_of_its_absolute_path() {
        let uri = file_uri(Path::new("bundle.lv2/manifest.ttl"));
        let here = std::env::current_dir().unwrap().join("bundle.lv2/manifest.ttl");
        assert_eq!(uri_to_path(&uri), Some(here), "{uri}");
    }

    #[test]
    fn a_plugin_needing_an_unknown_feature_is_reported() {
        let root = std::env::temp_dir().join(format!("fc-lv2-feature-{}", std::process::id()));
        let dir = root.join("Needy.lv2");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.ttl"),
            "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n<urn:test:needy> a lv2:Plugin ; lv2:binary <n.so> ; lv2:requiredFeature <urn:test:unheard-of> ;\n\
             lv2:port [ a lv2:InputPort , lv2:AudioPort ; lv2:index 0 ] , [ a lv2:OutputPort , lv2:AudioPort ; lv2:index 1 ] .\n",
        )
        .unwrap();
        let (found, refused) = scan(&dir).unwrap();
        assert!(found.is_empty());
        assert!(refused.len() == 1 && refused[0].contains("urn:test:unheard-of"), "{refused:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_mandatory_port_of_an_unknown_type_is_refused_an_optional_one_left_unconnected() {
        let root = std::env::temp_dir().join(format!("fc-lv2-ports-{}", std::process::id()));
        let dir = root.join("Events.lv2");
        std::fs::create_dir_all(&dir).unwrap();
        let bundle = |optional: &str| {
            format!(
                "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n@prefix ev: <http://lv2plug.in/ns/ext/event#> .\n\
                 <urn:test:events> a lv2:Plugin ; lv2:binary <e.so> ;\n\
                 lv2:port [ a lv2:InputPort , lv2:AudioPort ; lv2:index 0 ; lv2:symbol \"in\" ] ,\n\
                 [ a lv2:OutputPort , lv2:AudioPort ; lv2:index 1 ; lv2:symbol \"out\" ] ,\n\
                 [ a lv2:InputPort , lv2:CVPort ; lv2:index 2 ; lv2:symbol \"cv\" ] ,\n\
                 [ a lv2:InputPort , ev:EventPort ; lv2:index 3 ; lv2:symbol \"events\" {optional} ] .\n"
            )
        };
        std::fs::write(dir.join("manifest.ttl"), bundle("")).unwrap();
        let (found, refused) = scan(&dir).unwrap();
        assert!(found.is_empty());
        assert!(refused.len() == 1 && refused[0].contains("port 3 (events)"), "{refused:?}");
        std::fs::write(dir.join("manifest.ttl"), bundle("; lv2:portProperty lv2:connectionOptional")).unwrap();
        let (found, refused) = scan(&dir).unwrap();
        assert_eq!((found.len(), refused.len()), (1, 0), "{refused:?}");
        let b = &read_bundle(&dir).unwrap()[0];
        assert_eq!(b.ports.iter().map(|p| p.kind).collect::<Vec<_>>(), vec![PortKind::Audio, PortKind::Audio, PortKind::Cv, PortKind::Other]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ports_without_a_valid_index_sequence_and_atom_ports_of_other_buffers_are_refused() {
        let root = std::env::temp_dir().join(format!("fc-lv2-indexes-{}", std::process::id()));
        let dir = root.join("Indexes.lv2");
        std::fs::create_dir_all(&dir).unwrap();
        let scan_with = |third: &str| {
            let ttl = format!(
                "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n@prefix atom: <http://lv2plug.in/ns/ext/atom#> .\n\
                 <urn:test:indexes> a lv2:Plugin ; lv2:binary <i.so> ;\n\
                 lv2:port [ a lv2:InputPort , lv2:AudioPort ; lv2:index 0 ; lv2:symbol \"in\" ] ,\n\
                 [ a lv2:OutputPort , lv2:AudioPort ; lv2:index 1 ; lv2:symbol \"out\" ] ,\n\
                 [ a lv2:InputPort , {third} ; lv2:symbol \"third\" ] .\n"
            );
            std::fs::write(dir.join("manifest.ttl"), ttl).unwrap();
            scan(&dir).unwrap()
        };
        assert_eq!(scan_with("lv2:ControlPort ; lv2:index 2").0.len(), 1, "0, 1, 2: runs");
        for (third, why) in [
            ("lv2:ControlPort", "a port without a valid lv2:index"),
            ("lv2:ControlPort ; lv2:index 2.5", "a port without a valid lv2:index"),
            ("lv2:ControlPort ; lv2:index 1", "port indexes"),
            ("lv2:ControlPort ; lv2:index 3", "port indexes"),
            ("atom:AtomPort ; lv2:index 2 ; atom:bufferType atom:Double", "port 2 (third)"),
        ] {
            let (found, refused) = scan_with(third);
            assert!(found.is_empty(), "{third}");
            assert!(refused.len() == 1 && refused[0].contains(why), "{third}: {refused:?}");
        }
        let seq = "atom:AtomPort ; lv2:index 2 ; atom:bufferType atom:Sequence";
        assert_eq!(scan_with(seq).0.len(), 1, "an atom sequence port runs");
        // the same port node listed twice is one port (an RDF graph is a set of triples)
        std::fs::write(
            dir.join("manifest.ttl"),
            "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n\
             <urn:test:in> a lv2:InputPort , lv2:AudioPort ; lv2:index 0 ; lv2:symbol \"in\" .\n\
             <urn:test:out> a lv2:OutputPort , lv2:AudioPort ; lv2:index 1 ; lv2:symbol \"out\" .\n\
             <urn:test:indexes> a lv2:Plugin ; lv2:binary <i.so> ; lv2:port <urn:test:in> , <urn:test:out> .\n\
             <urn:test:indexes> lv2:port <urn:test:in> .\n",
        )
        .unwrap();
        let (found, refused) = scan(&dir).unwrap();
        assert_eq!((found.len(), refused.len()), (1, 0), "{refused:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_boolean_parameter_defaults_to_its_turtle_true() {
        let root = std::env::temp_dir().join(format!("fc-lv2-bool-{}", std::process::id()));
        let dir = root.join("Bool.lv2");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.ttl"),
            "@prefix lv2: <http://lv2plug.in/ns/lv2core#> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
             @prefix atom: <http://lv2plug.in/ns/ext/atom#> . @prefix patch: <http://lv2plug.in/ns/ext/patch#> .\n\
             <urn:test:bool#on> a lv2:Parameter ; rdfs:label \"On\" ; rdfs:range atom:Bool ; lv2:default true .\n\
             <urn:test:bool> a lv2:Plugin ; lv2:binary <b.so> ; patch:writable <urn:test:bool#on> ;\n\
             lv2:port [ a lv2:InputPort , lv2:AudioPort ; lv2:index 0 ; lv2:symbol \"in\" ] ,\n\
             [ a lv2:OutputPort , lv2:AudioPort ; lv2:index 1 ; lv2:symbol \"out\" ] ,\n\
             [ a lv2:InputPort , atom:AtomPort ; lv2:index 2 ; lv2:symbol \"control\" ; atom:bufferType atom:Sequence ] .\n",
        )
        .unwrap();
        let (found, _) = scan(&dir).unwrap();
        assert_eq!(found[0].param("urn:test:bool#on").map(|p| p.default), Some(1.0));
        let _ = std::fs::remove_dir_all(&root);
    }
}
